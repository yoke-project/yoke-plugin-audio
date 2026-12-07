//! PipeWire, reached through its own tools: `pw-dump --monitor` prints the graph and then every change of
//! it, so the Plugin follows the graph without reading it again on a clock; `wpctl` sets a volume, a mute,
//! the default, a card's profile and a port; `pw-metadata` moves a stream; `pw-record` measures a level,
//! one passive recording of each node measured, at a low rate, for as long as levels are wanted. Behind a trait, so that a test stands in for it.
//!
//! The tools reach the PipeWire the environment names — `PIPEWIRE_REMOTE`, which the Core sets for a unit
//! that needs `audio` — and are looked for where a distribution puts them, never on a `PATH`.

use std::collections::BTreeMap;
use std::io::{BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::graph::{Graph, Objects, METER_PREFIX};

/// A node whose level is measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meter {
    pub id: u32,
    /// What the recording is pointed at: the node's serial, else its name.
    pub target: String,
    /// An output is measured on its monitor: what it plays.
    pub monitor: bool,
}

/// The rate a level is measured at: the graph's own, so nothing is resampled, and a pipe's buffer of it
/// — pw-record writes whole buffers — fills in about a fiftieth of a second, as often as a meter moves.
pub const METER_RATE: u32 = 48000;

#[derive(Debug)]
pub enum AudioError {
    /// PipeWire, or its tools, cannot be reached.
    Unavailable(String),
    /// No node of that id, or not one of the kind the command takes.
    NotFound(String),
    /// The tool said no.
    Refused(String),
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioError::Unavailable(m) | AudioError::NotFound(m) | AudioError::Refused(m) => f.write_str(m),
        }
    }
}

#[async_trait]
pub trait AudioBackend: Send + Sync + 'static {
    /// The graph as it stands.
    fn graph(&self) -> Graph;
    /// Told once at every change of the graph.
    fn subscribe(&self) -> broadcast::Receiver<()>;
    /// Sets a node's volume, as a person reads it, in percent.
    async fn set_volume(&self, id: u32, volume_pct: u32) -> Result<(), AudioError>;
    async fn set_mute(&self, id: u32, mute: bool) -> Result<(), AudioError>;
    /// Makes an output or an input the default.
    async fn set_default(&self, id: u32) -> Result<(), AudioError>;
    /// Plays a stream on another output, or records it from another input, named by PipeWire's name.
    async fn move_stream(&self, stream: u32, to: &str) -> Result<(), AudioError>;
    /// Runs a card under one of its profiles, by index.
    async fn set_profile(&self, card: u32, profile: u32) -> Result<(), AudioError>;
    /// Puts an output or an input on one of its ports, by index.
    async fn set_port(&self, id: u32, port: u32) -> Result<(), AudioError>;
    /// Measures exactly these nodes: those already measured go on, the others start, any other stops. An
    /// empty list stops every one.
    fn meter(&self, meters: &[Meter]);
    /// The peak of each node measured since it was last asked, linear, 1 being full scale.
    fn peaks(&self) -> BTreeMap<u32, f32>;
}

/// One node measured: the recording, the loudest sample it read since its peak was last taken, whether it
/// read any, and the peak last taken.
struct Measuring {
    meter: Meter,
    child: Child,
    peak: Arc<AtomicU32>,
    fresh: Arc<AtomicBool>,
    last: f32,
}

impl Measuring {
    /// The recording is passive, so it keeps nothing awake, and a monitor, so that a Bluetooth headset
    /// measured is not switched to its headset mode as a recording would switch it.
    fn start(program: &str, meter: &Meter) -> std::io::Result<Measuring> {
        let mut props = format!(
            "{{ node.name = \"{METER_PREFIX}{}\" node.description = \"Level of {}\" node.passive = true node.dont-reconnect = true stream.monitor = true",
            meter.id, meter.id
        );
        if meter.monitor {
            props.push_str(" stream.capture.sink = true");
        }
        props.push_str(" }");
        let rate = METER_RATE.to_string();
        let mut command = Command::new(program);
        command
            .args(["--target", &meter.target, "--rate", &rate, "--channels", "1", "--format", "f32", "--latency", "20ms", "--raw", "-P", &props, "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // A recording never outlives the Plugin, however it ends.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let mut stdout = child.stdout.take().expect("pw-record's output is piped");
        let peak = Arc::new(AtomicU32::new(0f32.to_bits()));
        let fresh = Arc::new(AtomicBool::new(false));
        let (held, read) = (peak.clone(), fresh.clone());
        std::thread::Builder::new().name(format!("level {}", meter.id)).spawn(move || {
            let mut buffer = [0u8; 1024];
            let mut carried = 0;
            while let Ok(n) = stdout.read(&mut buffer[carried..]) {
                if n == 0 {
                    break;
                }
                let have = carried + n;
                let whole = have - have % 4;
                let loudest = buffer[..whole]
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs())
                    .fold(0f32, f32::max);
                let _ = held.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |p| {
                    (loudest > f32::from_bits(p)).then_some(loudest.to_bits())
                });
                read.store(true, Ordering::Release);
                buffer.copy_within(whole..have, 0);
                carried = have - whole;
            }
        })?;
        Ok(Measuring { meter: meter.clone(), child, peak, fresh, last: 0.0 })
    }

    /// The peak since it was last taken; the same again when nothing was read meanwhile, which is a buffer
    /// not yet written, not silence.
    fn take(&mut self) -> f32 {
        if self.fresh.swap(false, Ordering::Acquire) {
            self.last = f32::from_bits(self.peak.swap(0f32.to_bits(), Ordering::Relaxed));
        }
        self.last
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Where a tool is: the first of a distribution's places that holds it.
fn tool(name: &str) -> Result<String, AudioError> {
    ["/usr/bin", "/bin", "/usr/local/bin"]
        .iter()
        .map(|d| format!("{d}/{name}"))
        .find(|p| std::path::Path::new(p).exists())
        .ok_or_else(|| AudioError::Unavailable(format!("{name} is not installed")))
}

pub struct PipeWire {
    objects: Arc<Mutex<Objects>>,
    changed: broadcast::Sender<()>,
    wpctl: String,
    metadata: String,
    record: Option<String>,
    measuring: Mutex<BTreeMap<u32, Measuring>>,
}

impl Drop for PipeWire {
    fn drop(&mut self) {
        self.meter(&[]);
    }
}

impl PipeWire {
    /// Starts following the graph. Returns once the first picture is held, or with the reason none could
    /// be; a `pw-dump` that ends later says so on `ended`.
    pub fn start(ended: tokio::sync::oneshot::Sender<String>) -> Result<Arc<PipeWire>, AudioError> {
        let dump = tool("pw-dump")?;
        let wpctl = tool("wpctl")?;
        let metadata = tool("pw-metadata")?;
        let mut child = Command::new(&dump)
            .args(["--monitor", "--no-colors"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| AudioError::Unavailable(format!("pw-dump cannot be started: {e}")))?;
        let stdout = child.stdout.take().expect("pw-dump's output is piped");
        let objects = Arc::new(Mutex::new(Objects::default()));
        let (changed, _) = broadcast::channel(16);
        let (first_tx, first_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        {
            let (objects, changed) = (objects.clone(), changed.clone());
            std::thread::Builder::new()
                .name("pw-dump".into())
                .spawn(move || {
                    let mut first = Some(first_tx);
                    // pw-dump prints one JSON array after another: the whole graph, then each change.
                    for batch in serde_json::Deserializer::from_reader(BufReader::new(stdout)).into_iter::<Value>() {
                        let Ok(batch) = batch else { break };
                        objects.lock().unwrap().apply(&batch);
                        match first.take() {
                            Some(tx) => {
                                let _ = tx.send(Ok(()));
                            }
                            None => {
                                let _ = changed.send(());
                            }
                        }
                    }
                    let status = child.wait().map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                    let why = format!("pw-dump ended ({status}): PipeWire cannot be reached");
                    if let Some(tx) = first.take() {
                        let _ = tx.send(Err(why));
                    } else {
                        let _ = ended.send(why);
                    }
                })
                .map_err(|e| AudioError::Unavailable(e.to_string()))?;
        }
        match first_rx.recv() {
            Ok(Ok(())) => Ok(Arc::new(PipeWire {
                objects,
                changed,
                wpctl,
                metadata,
                // Without pw-record there are no levels, and everything else still is.
                record: tool("pw-record").ok(),
                measuring: Mutex::new(BTreeMap::new()),
            })),
            Ok(Err(why)) => Err(AudioError::Unavailable(why)),
            Err(_) => Err(AudioError::Unavailable("pw-dump said nothing".into())),
        }
    }

    async fn run(&self, program: &str, args: &[String]) -> Result<(), AudioError> {
        let out = tokio::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| AudioError::Unavailable(format!("{program} cannot be run: {e}")))?;
        if out.status.success() {
            Ok(())
        } else {
            let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(AudioError::Refused(if said.is_empty() { out.status.to_string() } else { said }))
        }
    }
}

#[async_trait]
impl AudioBackend for PipeWire {
    fn graph(&self) -> Graph {
        self.objects.lock().unwrap().graph()
    }

    fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changed.subscribe()
    }

    async fn set_volume(&self, id: u32, volume_pct: u32) -> Result<(), AudioError> {
        let level = format!("{:.2}", volume_pct as f64 / 100.0);
        self.run(&self.wpctl, &["set-volume".into(), id.to_string(), level]).await
    }

    async fn set_mute(&self, id: u32, mute: bool) -> Result<(), AudioError> {
        self.run(&self.wpctl, &["set-mute".into(), id.to_string(), if mute { "1" } else { "0" }.into()]).await
    }

    async fn set_default(&self, id: u32) -> Result<(), AudioError> {
        self.run(&self.wpctl, &["set-default".into(), id.to_string()]).await
    }

    async fn move_stream(&self, stream: u32, to: &str) -> Result<(), AudioError> {
        self.run(&self.metadata, &[stream.to_string(), "target.object".into(), to.to_string()]).await
    }

    async fn set_profile(&self, card: u32, profile: u32) -> Result<(), AudioError> {
        self.run(&self.wpctl, &["set-profile".into(), card.to_string(), profile.to_string()]).await
    }

    async fn set_port(&self, id: u32, port: u32) -> Result<(), AudioError> {
        self.run(&self.wpctl, &["set-route".into(), id.to_string(), port.to_string()]).await
    }

    fn meter(&self, meters: &[Meter]) {
        let mut measuring = self.measuring.lock().unwrap();
        let stale: Vec<u32> = measuring
            .iter()
            .filter(|(id, m)| !meters.contains(&m.meter) || m.meter.id != **id)
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            if let Some(m) = measuring.remove(&id) {
                m.stop();
            }
        }
        let Some(program) = &self.record else { return };
        for meter in meters {
            if measuring.contains_key(&meter.id) {
                continue;
            }
            match Measuring::start(program, meter) {
                Ok(m) => {
                    measuring.insert(meter.id, m);
                }
                Err(e) => eprintln!("audio: the level of {} cannot be measured: {e}", meter.id),
            }
        }
    }

    fn peaks(&self) -> BTreeMap<u32, f32> {
        let mut measuring = self.measuring.lock().unwrap();
        // A recording that ended — its node went — is let go.
        let ended: Vec<u32> =
            measuring.iter_mut().filter_map(|(id, m)| (!matches!(m.child.try_wait(), Ok(None))).then_some(*id)).collect();
        for id in ended {
            if let Some(m) = measuring.remove(&id) {
                m.stop();
            }
        }
        measuring.iter_mut().map(|(id, m)| (*id, m.take())).collect()
    }
}
