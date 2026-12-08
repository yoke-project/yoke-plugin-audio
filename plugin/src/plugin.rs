//! The audio Plugin: the outputs and inputs, the applications playing and recording, their volume and
//! mute, the defaults, as questions, commands, streams and occurrences.
//!
//! - **`audio.status` is a question and a stream of the same record**, with a sequence: the default
//!   output and input, each with its volume and mute. A client that subscribes and then asks holds the
//!   present, and drops what the stream brings at or below the sequence it was answered with. A change is
//!   counted once, whether or not the stream flows.
//! - **`audio.devices`** is every card with its profiles and every output and input with its ports, and
//!   **`audio.streams`** every application playing or recording with the output or input it is on, each
//!   whole at every change.
//! - **`audio.levels`** is the peak of every output, input and application since the last sample, about
//!   twenty times a second, for a meter: measured only while the stream flows, and asked, the last said.
//! - **`audio.output.level`** is the peak of the default output alone, on its monitor, as often: for a
//!   meter that stays on — a bar's —, it never records from an input.
//! - **The volume is the one a person reads on a slider**, as PipeWire's own tools show it, in percent: 100
//!   is a device's full scale, and up to 150 may be set.
//! - **A command is acknowledged when PipeWire has taken it**; what it changed arrives on the streams.
//! - **`audio.device.added` and `audio.device.removed`** say when an output or an input comes or goes — a
//!   headset connected, a USB card unplugged. Every occurrence carries its facts as JSON in its detail.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use yoke_sdk::plugin::{Capability, Command, Declaration, Event, Object, Outcome, Question, Severity, Stream, Unit};

use crate::backend::{AudioBackend, AudioError, Meter};
use crate::graph::{Card, Choice, Graph, Kind, Node};

pub const PLUGIN: &str = "com.yoke.audio";
/// The format every answer, sample and detail states as `schema`.
pub const SCHEMA: u32 = 1;

pub const STATUS: &str = "audio.status";
pub const DEVICES: &str = "audio.devices";
pub const STREAMS_OF: &str = "audio.streams";
pub const LEVELS: &str = "audio.levels";
pub const OUTPUT_LEVEL: &str = "audio.output.level";
pub const QUERIES: [&str; 4] = [STATUS, DEVICES, STREAMS_OF, LEVELS];

pub const VOLUME_SET: &str = "audio.volume.set";
pub const MUTE_SET: &str = "audio.mute.set";
pub const DEFAULT_SET: &str = "audio.default.set";
pub const STREAM_MOVE: &str = "audio.stream.move";
pub const PROFILE_SET: &str = "audio.profile.set";
pub const PORT_SET: &str = "audio.port.set";
pub const COMMANDS: [&str; 6] = [VOLUME_SET, MUTE_SET, DEFAULT_SET, STREAM_MOVE, PROFILE_SET, PORT_SET];

pub const STREAMS: [&str; 5] = [STATUS, DEVICES, STREAMS_OF, LEVELS, OUTPUT_LEVEL];

pub const DEVICE_ADDED: &str = "audio.device.added";
pub const DEVICE_REMOVED: &str = "audio.device.removed";
pub const OCCURRENCES: [&str; 2] = [DEVICE_ADDED, DEVICE_REMOVED];

/// The loudest a volume may be set, as a person reads it.
pub const MAX_VOLUME_PCT: u32 = 150;
/// How often the levels are sampled while they flow.
pub const LEVELS_EVERY: Duration = Duration::from_millis(50);
/// The longest a command waits for PipeWire's tools.
pub const COMMAND_WAIT: Duration = Duration::from_secs(10);

pub fn declaration() -> Declaration {
    let answer = |q: &&str| Capability { name: format!("query.{q}.answer"), governs: Object::Query(q.to_string()) };
    let accept = |c: &&str| Capability { name: format!("command.{c}.accept"), governs: Object::Command(c.to_string()) };
    let publish = |s: &&str| Capability { name: format!("stream.{s}.publish"), governs: Object::Stream(s.to_string()) };
    let report = |o: &&str| Capability { name: format!("event.{o}.report"), governs: Object::Occurrence(o.to_string()) };
    Declaration {
        id: PLUGIN.into(),
        needs: vec!["audio".into()],
        queries: QUERIES.iter().map(|q| q.to_string()).collect(),
        commands: COMMANDS.iter().map(|c| c.to_string()).collect(),
        streams: vec![
            // A change of the default or its volume is not one a client may miss.
            Stream { id: STATUS.into(), tolerates_loss: false, tolerates_reorder: false, max_frame: 0 },
            // The whole picture again each time, so a lost one is made good by the next.
            Stream { id: DEVICES.into(), tolerates_loss: true, tolerates_reorder: false, max_frame: 0 },
            Stream { id: STREAMS_OF.into(), tolerates_loss: true, tolerates_reorder: false, max_frame: 0 },
            // A meter's sample is stale by the next.
            Stream { id: LEVELS.into(), tolerates_loss: true, tolerates_reorder: false, max_frame: 0 },
            Stream { id: OUTPUT_LEVEL.into(), tolerates_loss: true, tolerates_reorder: false, max_frame: 0 },
        ],
        occurrences: OCCURRENCES.iter().map(|o| o.to_string()).collect(),
        capabilities: QUERIES
            .iter()
            .map(answer)
            .chain(COMMANDS.iter().map(accept))
            .chain(STREAMS.iter().map(publish))
            .chain(OCCURRENCES.iter().map(report))
            .collect(),
        ..Default::default()
    }
}

#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Audio(AudioError),
}

impl From<AudioError> for Error {
    fn from(e: AudioError) -> Self {
        Error::Audio(e)
    }
}

pub fn code(e: &Error) -> &'static str {
    match e {
        Error::Invalid(_) => "invalid",
        Error::Audio(AudioError::Unavailable(_)) => "unavailable",
        Error::Audio(AudioError::NotFound(_)) => "not_found",
        Error::Audio(AudioError::Refused(_)) => "backend",
    }
}

pub fn message(e: &Error) -> String {
    match e {
        Error::Invalid(m) => m.clone(),
        Error::Audio(e) => e.to_string(),
    }
}

fn input<T: DeserializeOwned>(what: &str, payload: &[u8]) -> Result<T, Error> {
    let payload = if payload.iter().all(u8::is_ascii_whitespace) { b"{}".as_slice() } else { payload };
    serde_json::from_slice(payload).map_err(|e| {
        let kind = match e.classify() {
            serde_json::error::Category::Data => "a field is missing, unknown or of the wrong type",
            _ => "it is not JSON",
        };
        Error::Invalid(format!("the payload is not what {what} takes: {kind}, at line {} column {}", e.line(), e.column()))
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NoInput {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeInput {
    pub id: u32,
    pub volume_pct: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MuteInput {
    pub id: u32,
    pub mute: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdInput {
    pub id: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveInput {
    pub id: u32,
    /// The output or input to move it to, by id.
    pub to: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileInput {
    pub card: u32,
    /// The profile's index, as the card lists it.
    pub profile: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortInput {
    /// The output or input, by id.
    pub id: u32,
    /// The port's index, as the output or input lists it.
    pub port: u32,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn device_json(n: &Node, default: bool) -> Value {
    json!({
        "id": n.id, "name": n.name, "description": n.description, "bus": n.bus, "form": n.form,
        "volume_pct": n.volume_pct, "mute": n.mute, "default": default,
        "card": n.card, "ports": n.ports.iter().map(choice_json).collect::<Vec<_>>(), "port": n.port,
    })
}

fn choice_json(c: &Choice) -> Value {
    json!({ "index": c.index, "name": c.name, "description": c.description, "available": c.available, "priority": c.priority })
}

fn card_json(c: &Card) -> Value {
    json!({
        "id": c.id, "name": c.name, "description": c.description, "bus": c.bus,
        "profiles": c.profiles.iter().map(choice_json).collect::<Vec<_>>(), "profile": c.profile,
    })
}

fn stream_json(g: &Graph, n: &Node) -> Value {
    let on = if n.kind == Kind::Playing { "output" } else { "input" };
    let mut v = json!({
        "id": n.id, "application": n.description, "binary": n.binary, "media": n.media,
        "volume_pct": n.volume_pct, "mute": n.mute,
    });
    v[on] = json!(g.target(n.id).map(|t| t.id));
    v
}

/// The status record's body: the defaults, with their volume and mute.
fn body(g: &Graph) -> Value {
    let brief = |n: Option<&Node>| {
        n.map(|n| {
            json!({ "id": n.id, "name": n.name, "description": n.description, "form": n.form, "volume_pct": n.volume_pct, "mute": n.mute })
        })
    };
    json!({ "output": brief(g.default_output()), "input": brief(g.default_input()) })
}

/// The nodes whose level is measured: every output, on its monitor, every input, and every application
/// playing. An application recording has the level of its input.
fn meters(g: &Graph) -> Vec<Meter> {
    let meter = |n: &Node, monitor: bool| Meter {
        id: n.id,
        target: n.serial.map(|s| s.to_string()).unwrap_or_else(|| n.name.clone()),
        monitor,
    };
    g.kind(Kind::Output)
        .map(|n| meter(n, true))
        .chain(g.kind(Kind::Input).map(|n| meter(n, false)))
        .chain(g.kind(Kind::Playing).map(|n| meter(n, false)))
        .collect()
}

/// The default output alone, on its monitor: what `audio.output.level` measures.
fn output_meter(g: &Graph) -> Vec<Meter> {
    g.default_output()
        .map(|n| Meter { id: n.id, target: n.serial.map(|s| s.to_string()).unwrap_or_else(|| n.name.clone()), monitor: true })
        .into_iter()
        .collect()
}

fn devices_body(g: &Graph) -> Value {
    let out = g.default_output().map(|n| n.id);
    let inp = g.default_input().map(|n| n.id);
    json!({
        "outputs": g.kind(Kind::Output).map(|n| device_json(n, Some(n.id) == out)).collect::<Vec<_>>(),
        "inputs": g.kind(Kind::Input).map(|n| device_json(n, Some(n.id) == inp)).collect::<Vec<_>>(),
        "cards": g.cards.values().map(card_json).collect::<Vec<_>>(),
    })
}

fn streams_body(g: &Graph) -> Value {
    json!({
        "playing": g.kind(Kind::Playing).map(|n| stream_json(g, n)).collect::<Vec<_>>(),
        "recording": g.kind(Kind::Recording).map(|n| stream_json(g, n)).collect::<Vec<_>>(),
    })
}

/// What the Plugin does on the Session, behind a trait so that a test can stand in for the Core.
pub trait Acts {
    fn answer(&self, q: &Question, payload: Vec<u8>) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn fail(&self, q: &Question, code: &str, message: &str) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn ack(&self, c: &Command, outcome: Outcome, line: &str) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    /// An occurrence, its facts as JSON in its detail.
    fn report(&self, occurrence: &str, severity: u8, line: &str, detail: Value) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
    fn emit(&self, stream: &str, payload: Vec<u8>) -> impl std::future::Future<Output = Result<(), yoke_sdk::base::Error>>;
}

impl Acts for Unit {
    async fn answer(&self, q: &Question, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        Unit::answer(self, q, payload).await
    }
    async fn fail(&self, q: &Question, code: &str, message: &str) -> Result<(), yoke_sdk::base::Error> {
        Unit::fail(self, &q.id, code, message).await
    }
    async fn ack(&self, c: &Command, outcome: Outcome, line: &str) -> Result<(), yoke_sdk::base::Error> {
        Unit::ack(self, c, outcome, line).await
    }
    async fn report(&self, occurrence: &str, severity: u8, line: &str, detail: Value) -> Result<(), yoke_sdk::base::Error> {
        Unit::report(self, occurrence, Some(Severity::of(severity)), line, detail.to_string().into_bytes()).await
    }
    async fn emit(&self, stream: &str, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        Unit::emit(self, stream, payload).await
    }
}

/// The status as last said, and what counts it.
struct Status {
    sequence: u64,
    body: Value,
    at: u64,
}

impl Status {
    fn record(&self) -> Value {
        let mut v = json!({ "schema": SCHEMA, "sequence": self.sequence, "at": self.at });
        if let (Some(v), Some(body)) = (v.as_object_mut(), self.body.as_object()) {
            v.extend(body.clone());
        }
        v
    }
}

pub type Backend = Result<Arc<dyn AudioBackend>, AudioError>;

pub struct Audio {
    pub backend: Backend,
    status: Mutex<Status>,
    /// What each whole-picture stream last emitted, so that an unchanged picture is not emitted again.
    devices: Mutex<String>,
    streams: Mutex<String>,
    /// The levels last sampled.
    levels: Mutex<Value>,
    /// The outputs and inputs as last read, by id, so that one coming or going is reported; `None` before
    /// the first reading, which reports nothing.
    known: Mutex<Option<BTreeMap<u32, Node>>>,
    status_flows: AtomicBool,
    devices_flow: AtomicBool,
    streams_flow: AtomicBool,
    levels_flow: AtomicBool,
    output_level_flows: AtomicBool,
}

impl Audio {
    pub fn new(backend: Backend) -> Arc<Audio> {
        Arc::new(Audio {
            backend,
            status: Mutex::new(Status { sequence: 0, body: Value::Null, at: now_ms() }),
            devices: Mutex::new(String::new()),
            streams: Mutex::new(String::new()),
            levels: Mutex::new(json!({})),
            known: Mutex::new(None),
            status_flows: AtomicBool::new(false),
            devices_flow: AtomicBool::new(false),
            streams_flow: AtomicBool::new(false),
            levels_flow: AtomicBool::new(false),
            output_level_flows: AtomicBool::new(false),
        })
    }

    fn pipewire(&self) -> Result<&dyn AudioBackend, Error> {
        match &self.backend {
            Ok(b) => Ok(b.as_ref()),
            Err(e) => Err(Error::Audio(AudioError::Unavailable(e.to_string()))),
        }
    }

    fn flag(&self, stream: &str) -> Option<&AtomicBool> {
        match stream {
            STATUS => Some(&self.status_flows),
            DEVICES => Some(&self.devices_flow),
            STREAMS_OF => Some(&self.streams_flow),
            LEVELS => Some(&self.levels_flow),
            OUTPUT_LEVEL => Some(&self.output_level_flows),
            _ => None,
        }
    }

    /// The nodes measured: every one while the levels flow, the default output alone while only its level
    /// does, none otherwise.
    fn measured(&self, g: &Graph) -> Vec<Meter> {
        if self.levels_flow.load(Ordering::Relaxed) {
            meters(g)
        } else if self.output_level_flows.load(Ordering::Relaxed) {
            output_meter(g)
        } else {
            Vec::new()
        }
    }

    /// Reads the graph and says what changed: the status counted and emitted where it flows, the devices
    /// and the streams emitted where they flow and changed, an output or an input that came or went
    /// reported. The first reading counts as sequence 1 and reports nothing.
    pub async fn refresh(&self, u: &impl Acts) -> Result<(), yoke_sdk::base::Error> {
        let Ok(b) = &self.backend else { return Ok(()) };
        let g = b.graph();
        let mut first = Ok(());
        let next = body(&g);
        let record = {
            let mut status = self.status.lock().unwrap();
            if status.body == next {
                None
            } else {
                status.body = next;
                status.sequence += 1;
                status.at = now_ms();
                Some(status.record())
            }
        };
        if let Some(record) = record {
            if self.status_flows.load(Ordering::Relaxed) {
                first = u.emit(STATUS, record.to_string().into_bytes()).await;
            }
        }
        if self.devices_flow.load(Ordering::Relaxed) {
            first = first.and(self.emit_whole(u, DEVICES, devices_body(&g), false).await);
        }
        if self.streams_flow.load(Ordering::Relaxed) {
            first = first.and(self.emit_whole(u, STREAMS_OF, streams_body(&g), false).await);
        }
        if self.levels_flow.load(Ordering::Relaxed) || self.output_level_flows.load(Ordering::Relaxed) {
            b.meter(&self.measured(&g));
        }
        first.and(self.occurrences(u, &g).await)
    }

    async fn occurrences(&self, u: &impl Acts, g: &Graph) -> Result<(), yoke_sdk::base::Error> {
        let now: BTreeMap<u32, Node> =
            g.nodes.values().filter(|n| matches!(n.kind, Kind::Output | Kind::Input)).map(|n| (n.id, n.clone())).collect();
        let before = self.known.lock().unwrap().replace(now.clone());
        let Some(before) = before else { return Ok(()) };
        let mut first = Ok(());
        for n in now.values().filter(|n| !before.contains_key(&n.id)) {
            let line = format!("{} {} came", n.kind.as_str(), n.description);
            let detail = json!({ "schema": SCHEMA, "line": line, "id": n.id, "name": n.name, "description": n.description, "kind": n.kind.as_str(), "bus": n.bus });
            first = first.and(u.report(DEVICE_ADDED, 10, &line, detail).await);
        }
        for n in before.values().filter(|n| !now.contains_key(&n.id)) {
            let line = format!("{} {} went", n.kind.as_str(), n.description);
            let detail = json!({ "schema": SCHEMA, "line": line, "id": n.id, "name": n.name, "description": n.description, "kind": n.kind.as_str(), "bus": n.bus });
            first = first.and(u.report(DEVICE_REMOVED, 10, &line, detail).await);
        }
        first
    }

    async fn emit_whole(&self, u: &impl Acts, stream: &str, body: Value, always: bool) -> Result<(), yoke_sdk::base::Error> {
        let picture = body.to_string();
        {
            let mut last = if stream == DEVICES { self.devices.lock().unwrap() } else { self.streams.lock().unwrap() };
            if !always && *last == picture {
                return Ok(());
            }
            last.clone_from(&picture);
        }
        let mut v = json!({ "schema": SCHEMA, "at": now_ms() });
        if let (Some(v), Some(body)) = (v.as_object_mut(), body.as_object()) {
            v.extend(body.clone());
        }
        u.emit(stream, v.to_string().into_bytes()).await
    }

    /// A stream was activated: it is given the present picture at once; the levels start being measured.
    pub async fn activated(&self, u: &impl Acts, stream: &str) -> Result<(), yoke_sdk::base::Error> {
        let Some(flag) = self.flag(stream) else { return Ok(()) };
        flag.store(true, Ordering::Relaxed);
        let Ok(b) = &self.backend else { return Ok(()) };
        match stream {
            LEVELS | OUTPUT_LEVEL => {
                b.meter(&self.measured(&b.graph()));
                Ok(())
            }
            STATUS => {
                let record = self.status.lock().unwrap().record();
                u.emit(STATUS, record.to_string().into_bytes()).await
            }
            DEVICES => self.emit_whole(u, DEVICES, devices_body(&b.graph()), true).await,
            _ => self.emit_whole(u, STREAMS_OF, streams_body(&b.graph()), true).await,
        }
    }

    pub fn stopped(&self, stream: &str) {
        if let Some(flag) = self.flag(stream) {
            flag.store(false, Ordering::Relaxed);
        }
        if stream == LEVELS || stream == OUTPUT_LEVEL {
            if let Ok(b) = &self.backend {
                b.meter(&self.measured(&b.graph()));
            }
        }
        if stream == LEVELS {
            *self.levels.lock().unwrap() = json!({});
        }
    }

    /// While the levels flow, samples them: the peak of every node measured since the last sample, an
    /// application recording given the level of the input it records from.
    pub async fn sample(&self, u: &impl Acts) -> Result<(), yoke_sdk::base::Error> {
        let (all, output) = (self.levels_flow.load(Ordering::Relaxed), self.output_level_flows.load(Ordering::Relaxed));
        if !all && !output {
            return Ok(());
        }
        let Ok(b) = &self.backend else { return Ok(()) };
        let peaks = b.peaks();
        let g = b.graph();
        let round = |p: f32| (f64::from(p.clamp(0.0, 1.0)) * 1000.0).round() / 1000.0;
        let mut first = Ok(());
        if output {
            let out = g.default_output().map(|n| n.id);
            let peak = out.and_then(|id| peaks.get(&id)).map(|p| round(*p));
            let sample = json!({ "schema": SCHEMA, "at": now_ms(), "output": out, "peak": peak });
            first = u.emit(OUTPUT_LEVEL, sample.to_string().into_bytes()).await;
        }
        if !all {
            return first;
        }
        let mut levels = serde_json::Map::new();
        for (id, peak) in &peaks {
            levels.insert(id.to_string(), json!(round(*peak)));
        }
        for n in g.kind(Kind::Recording) {
            if let Some(peak) = g.target(n.id).and_then(|i| peaks.get(&i.id)) {
                levels.insert(n.id.to_string(), json!(round(*peak)));
            }
        }
        let levels = Value::Object(levels);
        *self.levels.lock().unwrap() = levels.clone();
        first.and(u.emit(LEVELS, json!({ "schema": SCHEMA, "at": now_ms(), "levels": levels }).to_string().into_bytes()).await)
    }

    pub async fn answer(&self, query: &str, payload: &[u8]) -> Result<Vec<u8>, Error> {
        let _: NoInput = input(query, payload)?;
        let g = self.pipewire()?.graph();
        let v = match query {
            STATUS => self.status.lock().unwrap().record(),
            LEVELS => json!({ "schema": SCHEMA, "at": now_ms(), "levels": self.levels.lock().unwrap().clone() }),
            DEVICES | STREAMS_OF => {
                let body = if query == DEVICES { devices_body(&g) } else { streams_body(&g) };
                let mut v = json!({ "schema": SCHEMA });
                if let (Some(v), Some(body)) = (v.as_object_mut(), body.as_object()) {
                    v.extend(body.clone());
                }
                v
            }
            other => return Err(Error::Invalid(format!("{other} is not a question of {PLUGIN}"))),
        };
        Ok(v.to_string().into_bytes())
    }

    /// Carries a command out, and returns the line it is acknowledged with.
    pub async fn act(&self, command: &str, payload: &[u8]) -> Result<String, Error> {
        let b = self.pipewire()?;
        let g = b.graph();
        let node = |id: u32, kinds: &[Kind]| {
            g.nodes
                .get(&id)
                .filter(|n| kinds.contains(&n.kind))
                .cloned()
                .ok_or_else(|| Error::Audio(AudioError::NotFound(format!("there is no {} of id {id}", kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(" or ")))))
        };
        let any = [Kind::Output, Kind::Input, Kind::Playing, Kind::Recording];
        match command {
            VOLUME_SET => {
                let i: VolumeInput = input(command, payload)?;
                if i.volume_pct > MAX_VOLUME_PCT {
                    return Err(Error::Invalid(format!("a volume is at most {MAX_VOLUME_PCT}%, not {}%", i.volume_pct)));
                }
                let n = node(i.id, &any)?;
                b.set_volume(n.id, i.volume_pct).await?;
                Ok(format!("{} is at {}%", n.description, i.volume_pct))
            }
            MUTE_SET => {
                let i: MuteInput = input(command, payload)?;
                let n = node(i.id, &any)?;
                b.set_mute(n.id, i.mute).await?;
                Ok(format!("{} is {}", n.description, if i.mute { "muted" } else { "unmuted" }))
            }
            DEFAULT_SET => {
                let i: IdInput = input(command, payload)?;
                let n = node(i.id, &[Kind::Output, Kind::Input])?;
                b.set_default(n.id).await?;
                Ok(format!("{} is the default {}", n.description, n.kind.as_str()))
            }
            STREAM_MOVE => {
                let i: MoveInput = input(command, payload)?;
                let s = node(i.id, &[Kind::Playing, Kind::Recording])?;
                let fits = if s.kind == Kind::Playing { Kind::Output } else { Kind::Input };
                let to = node(i.to, &[fits])?;
                b.move_stream(s.id, &to.name).await?;
                Ok(format!("{} is on {}", s.description, to.description))
            }
            PROFILE_SET => {
                let i: ProfileInput = input(command, payload)?;
                let card = g
                    .cards
                    .get(&i.card)
                    .ok_or_else(|| Error::Audio(AudioError::NotFound(format!("there is no card of id {}", i.card))))?;
                let profile = card.profiles.iter().find(|p| p.index == i.profile).ok_or_else(|| {
                    Error::Audio(AudioError::NotFound(format!("{} has no profile of index {}", card.description, i.profile)))
                })?;
                b.set_profile(card.id, profile.index).await?;
                Ok(format!("{} runs {}", card.description, profile.description))
            }
            PORT_SET => {
                let i: PortInput = input(command, payload)?;
                let n = node(i.id, &[Kind::Output, Kind::Input])?;
                let port = n.ports.iter().find(|p| p.index == i.port).ok_or_else(|| {
                    Error::Audio(AudioError::NotFound(format!("{} has no port of index {}", n.description, i.port)))
                })?;
                b.set_port(n.id, port.index).await?;
                Ok(format!("{} is on {}", n.description, port.description))
            }
            other => Err(Error::Invalid(format!("{other} is not a command of {PLUGIN}"))),
        }
    }
}

pub async fn handle(u: &impl Acts, event: &Event, a: &Audio) -> Result<(), yoke_sdk::base::Error> {
    match event {
        Event::Question(q) if QUERIES.contains(&q.r#type.as_str()) => match a.answer(&q.r#type, &q.payload).await {
            Ok(answer) => u.answer(q, answer).await,
            Err(e) => u.fail(q, code(&e), &message(&e)).await,
        },
        Event::Command(c) if COMMANDS.contains(&c.r#type.as_str()) => {
            match tokio::time::timeout(COMMAND_WAIT, a.act(&c.r#type, &c.payload)).await {
                Ok(Ok(line)) => u.ack(c, Outcome::Done, &line).await,
                Ok(Err(e)) => u.ack(c, Outcome::Failed, &format!("{}: {}", code(&e), message(&e))).await,
                Err(_) => u.ack(c, Outcome::Failed, "backend: PipeWire did not answer").await,
            }
        }
        _ => Ok(()),
    }
}
