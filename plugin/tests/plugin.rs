//! The Plugin against a PipeWire that is not there: objects as `pw-dump` prints them, folded by the
//! Plugin's own graph, stand in for the daemon, and a recorder for the Core.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use std::collections::BTreeMap;

use audio::backend::{AudioBackend, AudioError, Meter};
use audio::graph::{volume_pct, Graph, Kind, Objects};
use audio::plugin::*;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use yoke_sdk::plugin::{Command, Event, Outcome, Question};

fn node(id: u64, class: &str, name: &str, props: Value, channels: &[f64], mute: bool) -> Value {
    let mut p = json!({ "media.class": class, "node.name": name });
    p.as_object_mut().unwrap().extend(props.as_object().unwrap().clone());
    json!({
        "id": id, "type": "PipeWire:Interface:Node",
        "info": { "props": p, "params": { "Props": [ { "channelVolumes": channels, "mute": mute } ] } },
    })
}

fn defaults(sink: &str, source: &str) -> Value {
    json!({
        "id": 40, "type": "PipeWire:Interface:Metadata", "props": { "metadata.name": "default" },
        "metadata": [
            { "subject": 0, "key": "default.audio.sink", "value": { "name": sink } },
            { "subject": 0, "key": "default.audio.source", "value": { "name": source } },
        ],
    })
}

/// A route of a card, as pw-dump prints it: its info a count followed by keys and values, flat; offered on
/// the card's device `device` under the duplex profile, 1, and the one of its direction, 2 or 3.
fn route(index: u64, device: u64, direction: &str, port_type: &str, available: &str) -> Value {
    let alone = if direction == "Output" { 2 } else { 3 };
    json!({
        "index": index, "device": device, "devices": [device], "profiles": [alone, 1], "direction": direction,
        "name": format!("analog-{port_type}"), "description": port_type.to_uppercase(), "available": available,
        "priority": 100 - index, "info": [1, "port.type", port_type],
    })
}

fn profile(index: u64, name: &str, description: &str, available: &str) -> Value {
    json!({ "index": index, "name": name, "description": description, "available": available, "priority": index * 10 })
}

/// A laptop: speakers and a microphone on PCI, a headset on Bluetooth, and a browser playing on the headset.
fn laptop() -> Value {
    json!([
        { "id": 10, "type": "PipeWire:Interface:Device", "info": {
            "props": { "media.class": "Audio/Device", "device.name": "alsa_card.pci", "device.description": "Built-in Audio",
                       "device.api": "alsa", "device.bus": "pci" },
            "params": {
                "EnumProfile": [
                    profile(0, "off", "Off", "yes"),
                    profile(1, "output:analog-stereo+input:analog-stereo", "Analog Stereo Duplex", "yes"),
                    profile(2, "output:analog-stereo", "Analog Stereo Output", "yes"),
                ],
                "Profile": [profile(1, "output:analog-stereo+input:analog-stereo", "Analog Stereo Duplex", "yes")],
                "EnumRoute": [
                    route(0, 0, "Input", "mic", "unknown"),
                    route(2, 3, "Output", "speaker", "unknown"),
                    route(3, 3, "Output", "headphones", "no"),
                ],
                "Route": [route(0, 0, "Input", "mic", "unknown"), route(2, 3, "Output", "speaker", "unknown")] } } },
        { "id": 11, "type": "PipeWire:Interface:Device", "info": { "props": { "device.api": "bluez5", "device.form-factor": "headset" } } },
        node(20, "Audio/Sink", "speakers", json!({ "node.description": "Speakers", "device.id": 10, "card.profile.device": 3 }), &[0.125, 0.125], false),
        node(21, "Audio/Source", "mic", json!({ "node.description": "Microphone", "device.id": 10, "card.profile.device": 0 }), &[1.0, 1.0], false),
        node(22, "Audio/Sink", "headset", json!({ "node.description": "Headset", "device.id": 11 }), &[0.216, 0.216], false),
        node(30, "Stream/Output/Audio", "Browser", json!({ "application.name": "Browser", "application.process.binary": "browser", "media.name": "Playback" }), &[1.0, 1.0], false),
        node(31, "Video/Source", "camera", json!({}), &[], false),
        { "id": 50, "type": "PipeWire:Interface:Link", "info": { "output-node-id": 30, "input-node-id": 22, "state": "active" } },
        defaults("headset", "mic"),
    ])
}

/// PipeWire as the Plugin sees it: the objects it was given, and what it was asked to do.
struct Fake {
    objects: Mutex<Objects>,
    asked: Mutex<Vec<String>>,
    changed: broadcast::Sender<()>,
    /// The nodes measured, and the peaks the next sample reads.
    meters: Mutex<Vec<Meter>>,
    peaks: Mutex<BTreeMap<u32, f32>>,
}

impl Fake {
    fn new() -> Arc<Fake> {
        let mut objects = Objects::default();
        objects.apply(&laptop());
        Arc::new(Fake {
            objects: Mutex::new(objects),
            asked: Mutex::new(vec![]),
            changed: broadcast::channel(4).0,
            meters: Mutex::new(vec![]),
            peaks: Mutex::new(BTreeMap::new()),
        })
    }
    fn print(&self, batch: Value) {
        self.objects.lock().unwrap().apply(&batch);
    }
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

#[async_trait]
impl AudioBackend for Fake {
    fn graph(&self) -> Graph {
        self.objects.lock().unwrap().graph()
    }
    fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changed.subscribe()
    }
    async fn set_volume(&self, id: u32, volume_pct: u32) -> Result<(), AudioError> {
        self.asked.lock().unwrap().push(format!("volume {id} {volume_pct}"));
        Ok(())
    }
    async fn set_mute(&self, id: u32, mute: bool) -> Result<(), AudioError> {
        self.asked.lock().unwrap().push(format!("mute {id} {mute}"));
        Ok(())
    }
    async fn set_default(&self, id: u32) -> Result<(), AudioError> {
        self.asked.lock().unwrap().push(format!("default {id}"));
        Ok(())
    }
    async fn move_stream(&self, stream: u32, to: &str) -> Result<(), AudioError> {
        self.asked.lock().unwrap().push(format!("move {stream} {to}"));
        Ok(())
    }
    async fn set_profile(&self, card: u32, profile: u32) -> Result<(), AudioError> {
        self.asked.lock().unwrap().push(format!("profile {card} {profile}"));
        Ok(())
    }
    async fn set_port(&self, id: u32, port: u32) -> Result<(), AudioError> {
        self.asked.lock().unwrap().push(format!("port {id} {port}"));
        Ok(())
    }
    fn meter(&self, meters: &[Meter]) {
        *self.meters.lock().unwrap() = meters.to_vec();
    }
    fn peaks(&self) -> BTreeMap<u32, f32> {
        let measured: Vec<u32> = self.meters.lock().unwrap().iter().map(|m| m.id).collect();
        std::mem::take(&mut *self.peaks.lock().unwrap()).into_iter().filter(|(id, _)| measured.contains(id)).collect()
    }
}

#[derive(Default)]
struct Core {
    said: Mutex<Vec<String>>,
}

impl Core {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.said.lock().unwrap())
    }
    fn push(&self, line: String) -> Result<(), yoke_sdk::base::Error> {
        self.said.lock().unwrap().push(line);
        Ok(())
    }
}

impl Acts for Core {
    async fn answer(&self, _q: &Question, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        self.push(format!("answer {}", String::from_utf8_lossy(&payload)))
    }
    async fn fail(&self, _q: &Question, code: &str, message: &str) -> Result<(), yoke_sdk::base::Error> {
        self.push(format!("fail {code}: {message}"))
    }
    async fn ack(&self, _c: &Command, outcome: Outcome, line: &str) -> Result<(), yoke_sdk::base::Error> {
        self.push(format!("ack {outcome:?}: {line}"))
    }
    async fn report(&self, occurrence: &str, severity: u8, line: &str, detail: Value) -> Result<(), yoke_sdk::base::Error> {
        assert_eq!(detail["line"], line, "the detail carries the line a client reads");
        self.push(format!("report {occurrence} {severity}: {line}"))
    }
    async fn emit(&self, stream: &str, payload: Vec<u8>) -> Result<(), yoke_sdk::base::Error> {
        self.push(format!("emit {stream} {}", String::from_utf8_lossy(&payload)))
    }
}

fn question(r#type: &str) -> Event {
    Event::Question(Question { id: "q-1".into(), r#type: r#type.into(), payload: b"{}".to_vec() })
}

fn command(r#type: &str, payload: Value) -> Event {
    Event::Command(Command { id: "c-1".into(), r#type: r#type.into(), payload: payload.to_string().into_bytes() })
}

fn json_of(line: &str, skip: usize) -> Value {
    serde_json::from_str(line.splitn(skip + 1, ' ').nth(skip).unwrap()).unwrap()
}

#[test]
fn the_manifest_kept_is_the_manifest_declared() {
    assert_eq!(declaration().manifest(), include_str!("../com.yoke.audio.yaml"));
}

#[test]
fn every_object_declared_has_one_capability_and_audio_is_needed() {
    let d = declaration();
    assert_eq!(d.capabilities.len(), d.queries.len() + d.commands.len() + d.streams.len() + d.occurrences.len());
    assert_eq!(d.needs, vec!["audio".to_string()]);
}

#[test]
fn the_graph_is_what_pw_dump_printed_with_the_volume_a_person_reads() {
    let mut objects = Objects::default();
    objects.apply(&laptop());
    let g = objects.graph();
    // The camera is no node of audio's.
    assert_eq!(g.nodes.keys().copied().collect::<Vec<_>>(), vec![20, 21, 22, 30]);
    assert_eq!(volume_pct(&[0.125, 0.125]), 50, "the cube root of the linear volume");
    assert_eq!(g.nodes[&22].volume_pct, 60);
    assert_eq!(g.nodes[&22].bus.as_deref(), Some("bluetooth"));
    assert_eq!(g.nodes[&20].bus.as_deref(), Some("pci"));
    assert_eq!(g.default_output().map(|n| n.id), Some(22));
    assert_eq!(g.default_input().map(|n| n.id), Some(21));
    assert_eq!(g.target(30).map(|n| n.id), Some(22));
    assert_eq!(g.nodes[&30].kind, Kind::Playing);
    assert_eq!(g.nodes[&30].description, "Browser");
    // The form: the port the card has active for the node, else the form the device states.
    assert_eq!(g.nodes[&20].form.as_deref(), Some("speaker"));
    assert_eq!(g.nodes[&21].form.as_deref(), Some("mic"));
    assert_eq!(g.nodes[&22].form.as_deref(), Some("headset"));
    assert_eq!(g.nodes[&30].form, None, "an application has no form");

    // A change of one parameter keeps the rest; an object printed with no info is gone.
    objects.apply(&json!([{ "id": 22, "info": { "params": { "Props": [ { "channelVolumes": [0.512, 0.512], "mute": true } ] } } }]));
    objects.apply(&json!([{ "id": 30, "info": null }]));
    let g = objects.graph();
    assert_eq!((g.nodes[&22].volume_pct, g.nodes[&22].mute, g.nodes[&22].description.as_str()), (80, true, "Headset"));
    assert!(!g.nodes.contains_key(&30));
}

#[test]
fn a_card_has_its_profiles_and_an_output_the_ports_of_its_profile() {
    let mut objects = Objects::default();
    objects.apply(&laptop());
    let g = objects.graph();
    // The Bluetooth device states no media class of a card here: only the PCI card is one.
    assert_eq!(g.cards.keys().copied().collect::<Vec<_>>(), vec![10]);
    let card = &g.cards[&10];
    assert_eq!((card.description.as_str(), card.bus.as_deref(), card.profile), ("Built-in Audio", Some("pci"), Some(1)));
    assert_eq!(card.profiles.iter().map(|p| p.description.as_str()).collect::<Vec<_>>(), vec!["Off", "Analog Stereo Duplex", "Analog Stereo Output"]);
    let speakers = &g.nodes[&20];
    assert_eq!(speakers.card, Some(10));
    assert_eq!(speakers.ports.iter().map(|p| (p.index, p.available)).collect::<Vec<_>>(), vec![(2, true), (3, false)]);
    assert_eq!(speakers.port, Some(2));
    // The microphone has the input's port alone; the headset, on no card, none.
    assert_eq!(g.nodes[&21].ports.iter().map(|p| p.index).collect::<Vec<_>>(), vec![0]);
    assert_eq!((g.nodes[&22].card, g.nodes[&22].ports.len(), g.nodes[&22].port), (None, 0, None));

    // Under the output-only profile the microphone's port is not offered.
    objects.apply(&json!([{ "id": 10, "info": { "params": { "Profile": [profile(2, "output:analog-stereo", "Analog Stereo Output", "yes")] } } }]));
    let g = objects.graph();
    assert!(g.nodes[&21].ports.is_empty());
    assert_eq!(g.nodes[&20].ports.len(), 2);
}

#[test]
fn headphones_plugged_into_the_jack_are_headphones_on_the_same_output() {
    let mut objects = Objects::default();
    objects.apply(&laptop());
    // The card switches its output route to the headphones: the node stays, its form changes.
    objects.apply(&json!([{ "id": 10, "info": { "params": {
        "Route": [route(0, 0, "Input", "mic", "unknown"), route(3, 3, "Output", "headphones", "yes")] } } }]));
    let g = objects.graph();
    assert_eq!(g.nodes[&20].form.as_deref(), Some("headphones"));
    assert_eq!(g.nodes[&20].port, Some(3), "the port active is the route the card has on the node's device");
    assert_eq!(g.nodes[&21].form.as_deref(), Some("mic"));
}

#[test]
fn a_metadata_change_is_printed_alone_and_keeps_the_rest() {
    let mut objects = Objects::default();
    objects.apply(&laptop());
    // As pw-dump prints it: the default metadata with the one entry that changed.
    let changed = |key: &str, value: Value| {
        json!([{ "id": 40, "type": "PipeWire:Interface:Metadata", "props": { "metadata.name": "default" },
                 "metadata": [ { "subject": 0, "key": key, "value": value } ] }])
    };
    objects.apply(&changed("default.configured.audio.sink", json!({ "name": "headset" })));
    let g = objects.graph();
    assert_eq!((g.default_output().map(|n| n.id), g.default_input().map(|n| n.id)), (Some(22), Some(21)));
    objects.apply(&changed("default.audio.sink", json!({ "name": "speakers" })));
    assert_eq!(objects.graph().default_output().map(|n| n.id), Some(20));
    // A deletion printed with no entry changes nothing; an entry with no value goes.
    objects.apply(&json!([{ "id": 40, "type": "PipeWire:Interface:Metadata", "props": { "metadata.name": "default" }, "metadata": [] }]));
    assert_eq!(objects.graph().default_output().map(|n| n.id), Some(20));
    objects.apply(&changed("default.audio.sink", Value::Null));
    assert_eq!(objects.graph().default_output(), None);
}

#[tokio::test]
async fn the_status_is_counted_once_per_change_and_a_late_client_joins_it() {
    let (fake, core) = (Fake::new(), Core::default());
    let a = Audio::new(Ok(fake.clone()));
    a.refresh(&core).await.unwrap();
    assert!(core.take().is_empty(), "the first reading reports nothing and emits nothing");
    handle(&core, &question(STATUS), &a).await.unwrap();
    let s = json_of(&core.take()[0], 1);
    assert_eq!(s["sequence"], 1);
    assert_eq!((s["output"]["id"].clone(), s["output"]["volume_pct"].clone()), (json!(22), json!(60)));
    assert_eq!((s["output"]["form"].clone(), s["input"]["form"].clone()), (json!("headset"), json!("mic")));
    assert_eq!(s["input"]["description"], "Microphone");

    // Nothing changed: nothing counted.
    a.refresh(&core).await.unwrap();
    handle(&core, &question(STATUS), &a).await.unwrap();
    assert_eq!(json_of(&core.take()[0], 1)["sequence"], 1);

    // A client subscribes, then asks: the stream's first sample and the answer are one record.
    a.activated(&core, STATUS).await.unwrap();
    handle(&core, &question(STATUS), &a).await.unwrap();
    let said = core.take();
    assert_eq!(json_of(&said[0], 2), json_of(&said[1], 1));

    // The default moves to the speakers: counted, and emitted while the stream flows.
    fake.print(json!([defaults("speakers", "mic")]));
    a.refresh(&core).await.unwrap();
    let next = json_of(&core.take()[0], 2);
    assert_eq!((next["sequence"].clone(), next["output"]["description"].clone()), (json!(2), json!("Speakers")));
}

#[tokio::test]
async fn an_output_coming_or_going_is_reported_and_the_pictures_flow_whole() {
    let (fake, core) = (Fake::new(), Core::default());
    let a = Audio::new(Ok(fake.clone()));
    a.refresh(&core).await.unwrap();
    a.activated(&core, DEVICES).await.unwrap();
    a.activated(&core, STREAMS_OF).await.unwrap();
    let said = core.take();
    let devices = json_of(&said[0], 2);
    assert_eq!(devices["outputs"].as_array().unwrap().len(), 2);
    assert_eq!(devices["outputs"][1]["default"], true);
    assert_eq!((devices["outputs"][0]["card"].clone(), devices["outputs"][0]["port"].clone()), (json!(10), json!(2)));
    assert_eq!(devices["outputs"][0]["ports"][1]["description"], "HEADPHONES");
    assert_eq!(devices["outputs"][0]["ports"][1]["available"], false);
    assert_eq!((devices["cards"][0]["id"].clone(), devices["cards"][0]["profile"].clone()), (json!(10), json!(1)));
    assert_eq!(devices["cards"][0]["profiles"][2]["name"], "output:analog-stereo");
    let streams = json_of(&said[1], 2);
    assert_eq!((streams["playing"][0]["application"].clone(), streams["playing"][0]["output"].clone()), (json!("Browser"), json!(22)));

    // The headset goes: reported, and the default falls to nobody until PipeWire names another.
    fake.print(json!([{ "id": 22, "info": null }, { "id": 50, "info": null }]));
    a.refresh(&core).await.unwrap();
    let said = core.take();
    assert!(said.contains(&format!("report {DEVICE_REMOVED} 10: output Headset went")), "{said:?}");
    assert!(said.iter().any(|l| l.starts_with(&format!("emit {DEVICES} "))), "{said:?}");

    // A USB card comes.
    fake.print(json!([node(23, "Audio/Sink", "usb", json!({ "node.description": "USB Card" }), &[1.0, 1.0], false)]));
    a.refresh(&core).await.unwrap();
    assert!(core.take().contains(&format!("report {DEVICE_ADDED} 10: output USB Card came")));

    // Nothing changed: the pictures are not emitted again.
    a.refresh(&core).await.unwrap();
    assert!(core.take().is_empty());
}

#[tokio::test]
async fn commands_reach_pipewire_and_what_does_not_fit_is_refused() {
    let (fake, core) = (Fake::new(), Core::default());
    let a = Audio::new(Ok(fake.clone()));
    handle(&core, &command(VOLUME_SET, json!({ "id": 22, "volume_pct": 75 })), &a).await.unwrap();
    handle(&core, &command(MUTE_SET, json!({ "id": 30, "mute": true })), &a).await.unwrap();
    handle(&core, &command(DEFAULT_SET, json!({ "id": 20 })), &a).await.unwrap();
    handle(&core, &command(STREAM_MOVE, json!({ "id": 30, "to": 20 })), &a).await.unwrap();
    handle(&core, &command(PROFILE_SET, json!({ "card": 10, "profile": 2 })), &a).await.unwrap();
    handle(&core, &command(PORT_SET, json!({ "id": 20, "port": 3 })), &a).await.unwrap();
    assert_eq!(fake.asked(), vec!["volume 22 75", "mute 30 true", "default 20", "move 30 speakers", "profile 10 2", "port 20 3"]);
    assert_eq!(
        core.take(),
        vec![
            "ack Done: Headset is at 75%",
            "ack Done: Browser is muted",
            "ack Done: Speakers is the default output",
            "ack Done: Browser is on Speakers",
            "ack Done: Built-in Audio runs Analog Stereo Output",
            "ack Done: Speakers is on HEADPHONES",
        ]
    );

    handle(&core, &command(VOLUME_SET, json!({ "id": 22, "volume_pct": 151 })), &a).await.unwrap();
    handle(&core, &command(VOLUME_SET, json!({ "id": 99, "volume_pct": 10 })), &a).await.unwrap();
    handle(&core, &command(DEFAULT_SET, json!({ "id": 30 })), &a).await.unwrap();
    handle(&core, &command(STREAM_MOVE, json!({ "id": 30, "to": 21 })), &a).await.unwrap();
    handle(&core, &command(MUTE_SET, json!({ "id": 22 })), &a).await.unwrap();
    handle(&core, &command(PROFILE_SET, json!({ "card": 11, "profile": 1 })), &a).await.unwrap();
    handle(&core, &command(PROFILE_SET, json!({ "card": 10, "profile": 9 })), &a).await.unwrap();
    handle(&core, &command(PORT_SET, json!({ "id": 21, "port": 2 })), &a).await.unwrap();
    handle(&core, &command(PORT_SET, json!({ "id": 30, "port": 0 })), &a).await.unwrap();
    assert!(fake.asked().is_empty(), "nothing that does not fit reaches PipeWire");
    let said = core.take();
    assert!(said[0].starts_with("ack Failed: invalid: a volume is at most 150%"), "{said:?}");
    assert!(said[1].starts_with("ack Failed: not_found: there is no"), "{said:?}");
    assert!(said[2].starts_with("ack Failed: not_found: there is no output or input of id 30"), "{said:?}");
    assert!(said[3].starts_with("ack Failed: not_found: there is no output of id 21"), "{said:?}");
    assert!(said[4].starts_with("ack Failed: invalid: the payload is not what audio.mute.set takes"), "{said:?}");
    assert!(said[5].starts_with("ack Failed: not_found: there is no card of id 11"), "{said:?}");
    assert!(said[6].starts_with("ack Failed: not_found: Built-in Audio has no profile of index 9"), "{said:?}");
    assert!(said[7].starts_with("ack Failed: not_found: Microphone has no port of index 2"), "{said:?}");
    assert!(said[8].starts_with("ack Failed: not_found: there is no output or input of id 30"), "{said:?}");
}

#[tokio::test]
async fn without_pipewire_every_question_and_command_is_failed_with_the_reason() {
    let core = Core::default();
    let a = Audio::new(Err(AudioError::Unavailable("pw-dump is not installed".into())));
    a.refresh(&core).await.unwrap();
    handle(&core, &question(STATUS), &a).await.unwrap();
    handle(&core, &command(MUTE_SET, json!({ "id": 1, "mute": true })), &a).await.unwrap();
    assert_eq!(
        core.take(),
        vec!["fail unavailable: pw-dump is not installed", "ack Failed: unavailable: pw-dump is not installed"]
    );
}

#[tokio::test]
async fn levels_are_measured_only_while_they_flow_and_a_recording_has_its_input_s() {
    let (fake, core) = (Fake::new(), Core::default());
    let a = Audio::new(Ok(fake.clone()));
    a.refresh(&core).await.unwrap();
    core.take();

    // Not flowing: nothing measured, nothing sampled.
    a.sample(&core).await.unwrap();
    assert!(core.take().is_empty());
    assert!(fake.meters.lock().unwrap().is_empty());

    // Flowing: every output on its monitor, every input, every application playing.
    a.activated(&core, LEVELS).await.unwrap();
    let measured: Vec<(u32, bool)> = fake.meters.lock().unwrap().iter().map(|m| (m.id, m.monitor)).collect();
    assert_eq!(measured, vec![(20, true), (22, true), (21, false), (30, false)]);

    // An application starts recording from the microphone; a node the Plugin measures with is none of
    // audio's, and the recording is measured by its input.
    fake.print(json!([
        node(32, "Stream/Input/Audio", "Recorder", json!({ "application.name": "Recorder" }), &[1.0], false),
        node(33, "Stream/Input/Audio", "audio-level.21", json!({}), &[1.0], false),
        { "id": 51, "type": "PipeWire:Interface:Link", "info": { "output-node-id": 21, "input-node-id": 32 } },
    ]));
    a.refresh(&core).await.unwrap();
    assert!(!fake.graph().nodes.contains_key(&33), "a meter is no application recording");
    assert_eq!(fake.meters.lock().unwrap().len(), 4, "a recording is not measured on its own");
    core.take();

    *fake.peaks.lock().unwrap() = BTreeMap::from([(22, 0.5), (21, 0.25), (30, 1.7)]);
    a.sample(&core).await.unwrap();
    let said = core.take();
    let sample = json_of(&said[0], 2);
    assert!(said[0].starts_with(&format!("emit {LEVELS} ")));
    assert_eq!(sample["levels"], json!({ "21": 0.25, "22": 0.5, "30": 1.0, "32": 0.25 }), "clamped to full scale");
    handle(&core, &question(LEVELS), &a).await.unwrap();
    assert_eq!(json_of(&core.take()[0], 1)["levels"], sample["levels"], "asked, the last said");

    // Stopped: nothing measured any more.
    a.stopped(LEVELS);
    assert!(fake.meters.lock().unwrap().is_empty());
    a.sample(&core).await.unwrap();
    assert!(core.take().is_empty());
}

#[tokio::test]
async fn the_output_level_measures_the_default_output_alone_and_never_an_input() {
    let (fake, core) = (Fake::new(), Core::default());
    let a = Audio::new(Ok(fake.clone()));
    a.refresh(&core).await.unwrap();
    core.take();

    // Flowing: the default output, the headset, on its monitor; no input, no application.
    a.activated(&core, OUTPUT_LEVEL).await.unwrap();
    let measured: Vec<(u32, bool)> = fake.meters.lock().unwrap().iter().map(|m| (m.id, m.monitor)).collect();
    assert_eq!(measured, vec![(22, true)]);

    *fake.peaks.lock().unwrap() = BTreeMap::from([(22, 0.4)]);
    a.sample(&core).await.unwrap();
    let said = core.take();
    assert_eq!(said.len(), 1, "the output's level alone is emitted: {said:?}");
    assert!(said[0].starts_with(&format!("emit {OUTPUT_LEVEL} ")));
    let sample = json_of(&said[0], 2);
    assert_eq!((sample["output"].clone(), sample["peak"].clone()), (json!(22), json!(0.4)));

    // The default moves to the speakers: they are measured instead.
    fake.print(json!([defaults("speakers", "mic")]));
    a.refresh(&core).await.unwrap();
    let measured: Vec<u32> = fake.meters.lock().unwrap().iter().map(|m| m.id).collect();
    assert_eq!(measured, vec![20]);
    core.take();

    // The mixer's levels flow too: every node; they stop, and the output alone is measured again.
    a.activated(&core, LEVELS).await.unwrap();
    assert_eq!(fake.meters.lock().unwrap().len(), 4);
    a.stopped(LEVELS);
    let measured: Vec<u32> = fake.meters.lock().unwrap().iter().map(|m| m.id).collect();
    assert_eq!(measured, vec![20], "the microphone is let go");

    a.stopped(OUTPUT_LEVEL);
    assert!(fake.meters.lock().unwrap().is_empty());
    a.sample(&core).await.unwrap();
    assert!(core.take().is_empty());
}
