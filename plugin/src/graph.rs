//! The audio graph as PipeWire describes it, read from the objects `pw-dump` prints: the cards with their
//! profiles, the outputs and the inputs with their ports, the applications playing and recording, which
//! output each plays to, and the defaults.
//!
//! Nothing here runs anything: it folds objects into a picture, so that a test can hand it objects.

use std::collections::BTreeMap;

use serde_json::Value;

/// The name every node the Plugin makes to measure a level starts with: none is a node a person has a
/// reason to see.
pub const METER_PREFIX: &str = "audio-level.";

/// What a node is to a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A device sound is played on: `Audio/Sink`.
    Output,
    /// A device sound is recorded from: `Audio/Source`.
    Input,
    /// An application playing: `Stream/Output/Audio`.
    Playing,
    /// An application recording: `Stream/Input/Audio`.
    Recording,
}

impl Kind {
    fn of(media_class: &str) -> Option<Kind> {
        match media_class {
            "Audio/Sink" => Some(Kind::Output),
            "Audio/Source" => Some(Kind::Input),
            "Stream/Output/Audio" => Some(Kind::Playing),
            "Stream/Input/Audio" => Some(Kind::Recording),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Output => "output",
            Kind::Input => "input",
            Kind::Playing => "playing",
            Kind::Recording => "recording",
        }
    }
}

/// One node of the graph a person has a reason to see.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: u32,
    /// PipeWire's serial of it, which a stream is pointed at by.
    pub serial: Option<u64>,
    pub kind: Kind,
    /// PipeWire's name for it, which the defaults name: `alsa_output.pci-0000_04_00.6.analog-stereo`.
    pub name: String,
    /// What a person reads: the device's description, or the application's name.
    pub description: String,
    /// The application's program, for a stream.
    pub binary: Option<String>,
    /// What the application says it is playing or recording: `Playback`, a song's title.
    pub media: Option<String>,
    /// The bus of the device it belongs to: `pci`, `usb`, `bluetooth`.
    pub bus: Option<String>,
    /// What an output or an input is to a person: `headphones`, `headset`, `speaker`, `hdmi`, `mic`,
    /// `webcam`, … — the type of the port the device has active for it, or else the form the device states.
    pub form: Option<String>,
    /// The volume as a person reads it on a slider, as PipeWire's own tools show it: the cube root of the
    /// channels' linear volume, in percent, 100 being the device's full scale.
    pub volume_pct: u32,
    pub mute: bool,
    /// The card an output or an input belongs to, by id.
    pub card: Option<u32>,
    /// The ports the card offers it under its active profile — speakers or headphones of one jack — and
    /// the one active, by index.
    pub ports: Vec<Choice>,
    pub port: Option<u32>,
}

/// One of a card's profiles, or one of an output's or an input's ports, as PipeWire enumerates it.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// PipeWire's index of it, which a command names.
    pub index: u32,
    /// PipeWire's name: `output:analog-stereo+input:analog-stereo`, `analog-output-headphones`.
    pub name: String,
    /// What a person reads: `Analog Stereo Duplex`, `Headphones`.
    pub description: String,
    /// False when PipeWire says it cannot be had now — headphones not plugged in, an HDMI port with no
    /// monitor; true when it can, or when it does not know.
    pub available: bool,
    pub priority: i64,
}

/// A card: a device that carries outputs and inputs, and the profile it runs them under.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub bus: Option<String>,
    pub profiles: Vec<Choice>,
    /// The active profile, by index.
    pub profile: Option<u32>,
}

/// The picture: every card, every node, the links between them, and the defaults by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    pub cards: BTreeMap<u32, Card>,
    pub nodes: BTreeMap<u32, Node>,
    /// A stream's id, and the ids of the nodes it is linked to.
    pub links: BTreeMap<u32, Vec<u32>>,
    pub default_output: Option<String>,
    pub default_input: Option<String>,
}

impl Graph {
    pub fn kind(&self, kind: Kind) -> impl Iterator<Item = &Node> {
        self.nodes.values().filter(move |n| n.kind == kind)
    }

    pub fn by_name(&self, name: &str) -> Option<&Node> {
        self.nodes.values().find(|n| n.name == name)
    }

    pub fn default_output(&self) -> Option<&Node> {
        self.default_output.as_deref().and_then(|n| self.by_name(n)).filter(|n| n.kind == Kind::Output)
    }

    pub fn default_input(&self) -> Option<&Node> {
        self.default_input.as_deref().and_then(|n| self.by_name(n)).filter(|n| n.kind == Kind::Input)
    }

    /// The output or input a stream is linked to, where it is linked to one.
    pub fn target(&self, stream: u32) -> Option<&Node> {
        self.links
            .get(&stream)?
            .iter()
            .filter_map(|id| self.nodes.get(id))
            .find(|n| matches!(n.kind, Kind::Output | Kind::Input))
    }
}

/// The volume a person reads, from PipeWire's linear volume of each channel.
pub fn volume_pct(channels: &[f64]) -> u32 {
    if channels.is_empty() {
        return 0;
    }
    let linear = channels.iter().sum::<f64>() / channels.len() as f64;
    (linear.max(0.0).cbrt() * 100.0).round() as u32
}

/// The objects `pw-dump` has printed so far, by id, folded into a picture on demand.
#[derive(Debug, Default)]
pub struct Objects {
    by_id: BTreeMap<u64, Value>,
}

impl Objects {
    /// Takes one batch `pw-dump` printed: an object with an `info` (or `props`) of null was removed, any
    /// other replaces what was held, its `info` merged so that a change of one parameter keeps the rest.
    pub fn apply(&mut self, batch: &Value) {
        for o in batch.as_array().into_iter().flatten() {
            let Some(id) = o.get("id").and_then(Value::as_u64) else { continue };
            let removed = o.get("info").is_some_and(Value::is_null) || o.get("props").is_some_and(Value::is_null);
            if removed {
                self.by_id.remove(&id);
                continue;
            }
            match self.by_id.get_mut(&id) {
                Some(held) => merge(held, o),
                None => {
                    self.by_id.insert(id, o.clone());
                }
            }
        }
    }

    pub fn graph(&self) -> Graph {
        let mut g = Graph::default();
        let devices: BTreeMap<u64, &Value> = self
            .by_id
            .iter()
            .filter(|(_, o)| kind_of(o) == "Device")
            .map(|(id, o)| (*id, o))
            .collect();
        for (id, d) in &devices {
            let props = &d["info"]["props"];
            if props["media.class"].as_str() != Some("Audio/Device") {
                continue;
            }
            let params = &d["info"]["params"];
            let name = props["device.name"].as_str().unwrap_or_default().to_string();
            g.cards.insert(
                *id as u32,
                Card {
                    id: *id as u32,
                    description: props["device.description"].as_str().or(props["device.nick"].as_str()).map(str::to_string).unwrap_or_else(|| name.clone()),
                    name,
                    bus: bus_of(d),
                    profiles: params["EnumProfile"].as_array().into_iter().flatten().filter_map(choice).collect(),
                    profile: active_profile(d),
                },
            );
        }
        for (id, o) in &self.by_id {
            match kind_of(o) {
                "Node" => {
                    let props = &o["info"]["props"];
                    let Some(kind) = props["media.class"].as_str().and_then(Kind::of) else { continue };
                    let text = |k: &str| props[k].as_str().map(str::to_string);
                    let name = text("node.name").unwrap_or_default();
                    if name.starts_with(METER_PREFIX) {
                        continue;
                    }
                    let description = match kind {
                        Kind::Output | Kind::Input => text("node.description").or(text("node.nick")),
                        Kind::Playing | Kind::Recording => text("application.name").or(text("node.description")),
                    }
                    .unwrap_or_else(|| name.clone());
                    let device = props["device.id"].as_u64().and_then(|d| devices.get(&d));
                    let form = match kind {
                        Kind::Output | Kind::Input => form_of(kind, props, device.copied()),
                        Kind::Playing | Kind::Recording => None,
                    };
                    let bus = device.and_then(|d| bus_of(d));
                    let (ports, port) = match (kind, device) {
                        (Kind::Output | Kind::Input, Some(d)) => ports_of(kind, props, d),
                        _ => (vec![], None),
                    };
                    let card = match kind {
                        Kind::Output | Kind::Input => props["device.id"].as_u64().map(|d| d as u32).filter(|d| g.cards.contains_key(d)),
                        Kind::Playing | Kind::Recording => None,
                    };
                    let p = o["info"]["params"]["Props"].as_array().and_then(|a| a.first());
                    let channels: Vec<f64> = p
                        .and_then(|p| p["channelVolumes"].as_array())
                        .map(|a| a.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default();
                    let mute = p.and_then(|p| p["mute"].as_bool()).unwrap_or(false);
                    g.nodes.insert(
                        *id as u32,
                        Node {
                            id: *id as u32,
                            serial: props["object.serial"].as_u64(),
                            kind,
                            name,
                            description,
                            binary: text("application.process.binary"),
                            media: text("media.name"),
                            bus,
                            form,
                            volume_pct: volume_pct(&channels),
                            mute,
                            card,
                            ports,
                            port,
                        },
                    );
                }
                "Link" => {
                    let info = &o["info"];
                    if let (Some(from), Some(to)) = (info["output-node-id"].as_u64(), info["input-node-id"].as_u64()) {
                        // A stream playing is linked from itself to an output; one recording, from an
                        // input to itself. Either way the stream is the key.
                        g.links.entry(from as u32).or_default().push(to as u32);
                        g.links.entry(to as u32).or_default().push(from as u32);
                    }
                }
                "Metadata" if o["props"]["metadata.name"] == "default" => {
                    for m in o["metadata"].as_array().into_iter().flatten() {
                        let name = m["value"]["name"].as_str().map(str::to_string);
                        match m["key"].as_str() {
                            Some("default.audio.sink") => g.default_output = name,
                            Some("default.audio.source") => g.default_input = name,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        for links in g.links.values_mut() {
            links.sort_unstable();
            links.dedup();
        }
        g
    }
}

/// An output's or an input's form: the `port.type` of the route its device has active for it — the one
/// whose `device` is the node's `card.profile.device`, in the node's direction — which is how a jack's
/// headphones differ from the speakers of the same card; else the `device.form-factor` the node or its
/// device states, which is how a Bluetooth headset says what it is.
fn form_of(kind: Kind, props: &Value, device: Option<&Value>) -> Option<String> {
    let direction = if kind == Kind::Output { "Output" } else { "Input" };
    let port = props["card.profile.device"].as_u64().and_then(|index| {
        device?["info"]["params"]["Route"].as_array()?.iter().find_map(|r| {
            if r["device"].as_u64() != Some(index) || r["direction"].as_str() != Some(direction) {
                return None;
            }
            // A route's info is a count followed by keys and values, flat.
            let info = r["info"].as_array()?;
            info.iter().skip(1).collect::<Vec<_>>().chunks(2).find_map(|kv| match kv {
                [k, v] if k.as_str() == Some("port.type") => v.as_str().map(str::to_string),
                _ => None,
            })
        })
    });
    let stated = || {
        props["device.form-factor"]
            .as_str()
            .or_else(|| device?["info"]["props"]["device.form-factor"].as_str())
            .map(str::to_string)
    };
    let form = port.filter(|p| p != "analog" && p != "unknown").or_else(stated)?;
    Some(
        match form.as_str() {
            "headphone" => "headphones",
            "hands-free" => "headset",
            "microphone" => "mic",
            f => f,
        }
        .to_string(),
    )
}

fn bus_of(device: &Value) -> Option<String> {
    let props = &device["info"]["props"];
    props["device.bus"]
        .as_str()
        .or(props["device.api"].as_str())
        .map(|b| if b == "bluez5" { "bluetooth".to_string() } else { b.to_string() })
}

/// A profile or a route as `EnumProfile` and `EnumRoute` print it.
fn choice(v: &Value) -> Option<Choice> {
    let index = v["index"].as_u64()? as u32;
    let name = v["name"].as_str().unwrap_or_default().to_string();
    Some(Choice {
        index,
        description: v["description"].as_str().map(str::to_string).unwrap_or_else(|| name.clone()),
        name,
        available: v["available"].as_str() != Some("no"),
        priority: v["priority"].as_i64().unwrap_or(0),
    })
}

fn active_profile(device: &Value) -> Option<u32> {
    device["info"]["params"]["Profile"].as_array()?.first()?["index"].as_u64().map(|i| i as u32)
}

/// An output's or an input's ports: the routes of its card in its direction that reach its
/// `card.profile.device` under the active profile; and the active one, the route the card has on that
/// device.
fn ports_of(kind: Kind, props: &Value, device: &Value) -> (Vec<Choice>, Option<u32>) {
    let Some(index) = props["card.profile.device"].as_u64() else { return (vec![], None) };
    let direction = if kind == Kind::Output { "Output" } else { "Input" };
    let params = &device["info"]["params"];
    let profile = active_profile(device).map(u64::from);
    let holds = |list: &Value, x: u64| list.as_array().is_some_and(|a| a.iter().any(|v| v.as_u64() == Some(x)));
    let ports = params["EnumRoute"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["direction"].as_str() == Some(direction) && holds(&r["devices"], index))
        .filter(|r| match profile {
            Some(p) if r["profiles"].is_array() => holds(&r["profiles"], p),
            _ => true,
        })
        .filter_map(choice)
        .collect();
    let port = params["Route"].as_array().and_then(|a| {
        a.iter()
            .find(|r| r["device"].as_u64() == Some(index) && r["direction"].as_str() == Some(direction))
            .and_then(|r| r["index"].as_u64())
            .map(|i| i as u32)
    });
    (ports, port)
}

fn kind_of(o: &Value) -> &str {
    o["type"].as_str().and_then(|t| t.rsplit(':').next()).unwrap_or("")
}

/// Merges what `pw-dump` printed again of an object into what was held: an object field by field, a
/// value replaced. A metadata object is printed with the entries that changed alone, so its entries are
/// merged by subject and key, one whose value is null taking the entry away.
fn merge(held: &mut Value, new: &Value) {
    match (held, new) {
        (Value::Object(h), Value::Object(n)) => {
            for (k, v) in n {
                match h.get_mut(k) {
                    Some(slot) if k == "metadata" => merge_entries(slot, v),
                    Some(slot) if slot.is_object() && v.is_object() => merge(slot, v),
                    _ => {
                        h.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (held, new) => *held = new.clone(),
    }
}

fn merge_entries(held: &mut Value, new: &Value) {
    let Some(entries) = held.as_array_mut() else {
        *held = new.clone();
        return;
    };
    for e in new.as_array().into_iter().flatten() {
        let same = |h: &Value| h["subject"] == e["subject"] && h["key"] == e["key"];
        entries.retain(|h| !same(h));
        if !e["value"].is_null() {
            entries.push(e.clone());
        }
    }
}
