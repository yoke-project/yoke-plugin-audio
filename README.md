# audio

A Yoke Plugin that reads and drives the host's audio through PipeWire: the cards and the profile each runs,
the outputs and the inputs and the port each is on, the applications playing and recording, their volume
and mute, the default output and input, and an application moved to another output.

| | |
| --- | --- |
| questions | `audio.status` (the default output and input, each with its volume and mute, with its sequence), `audio.devices` (every card with its profiles, every output and input with its ports, the default marked), `audio.streams` (every application playing or recording, with the output or input it is on), `audio.levels` (the levels last sampled) |
| commands | `audio.volume.set` `{id, volume_pct}`, `audio.mute.set` `{id, mute}`, `audio.default.set` `{id}`, `audio.stream.move` `{id, to}`, `audio.profile.set` `{card, profile}`, `audio.port.set` `{id, port}` |
| streams | `audio.status`: every change, none lost; `audio.devices` and `audio.streams`: the whole picture at every change; `audio.levels`: the levels, about twenty times a second, while it flows; `audio.output.level`: the default output's level alone, as often, while it flows |
| occurrences | `audio.device.added`, `audio.device.removed` (10): an output or an input came or went — a headset connected, a USB card unplugged |

Every payload is JSON and states `schema`; a question takes `{}`. An `id` is PipeWire's id of the node, as
the answers give it. Every occurrence carries its facts as JSON in its detail, which is what an interface
client receives.

**The volume is the one a person reads on a slider**, as PipeWire's own tools show it, in percent: 100 is a
device's full scale, and up to 150 may be set. A command is acknowledged once PipeWire has taken it; what
it changed arrives on the streams.

**Every output and input carries its `form`**, what it is to a person: `headphones`, `headset`, `speaker`,
`hdmi`, `mic`, `webcam`, or another word PipeWire uses, and `null` when nothing says. It is the type of the
port the card has active for it — so headphones plugged into a jack turn the same output from `speaker` to
`headphones` — or else the form the device states, as a Bluetooth headset does.

**A card runs under one profile**, which decides the outputs and inputs it offers: `Analog Stereo Duplex`,
`Digital Surround 5.1 (HDMI) Output`, a Bluetooth headset's high-fidelity playback or its headset mode, or
`Off`. Every card in `audio.devices` lists its `profiles`, each with its `index`, its `name`, its
`description`, whether it is `available` and its `priority`, and states the `profile` active, by index.
**An output or an input is on one port** of its card — the speakers or the headphones of one jack — and
lists the `ports` its card offers it under the active profile, alike, with the `port` active and the
`card` it belongs to. A profile or a port that is not `available` cannot be had now: headphones not
plugged in, an HDMI port with no monitor.

**An interface that attaches late** subscribes to `audio.status`, then asks it, and drops what the stream
brings at or below the sequence it was answered with.

The Plugin follows the graph with `pw-dump --monitor`, so it is told every change and reads nothing on a
clock, and acts with `wpctl` and `pw-metadata`: `pipewire` and `wireplumber` are what the host must carry.
It declares the need `audio`, and reaches the PipeWire the Core hands it. **A Core run as a service has no
person's session**, so no PipeWire of one: a device whose Core is a service runs a PipeWire its account can
reach, which is the deployment's to arrange.

**The levels are for a meter**: `audio.levels` carries, by id, the peak of every output, input and
application playing since the sample before, linear, 1 being full scale; an application recording has the
level of the input it records from. They are measured only while the stream flows, each node by a passive
recording of its own made with `pw-record` — an output on its monitor — named `audio-level.<id>`, which no
answer counts as an application recording. Measuring an input records from it, as any meter does; it is
marked as a monitor, so a Bluetooth headset measured stays in its high-fidelity mode. Without `pw-record`
the levels stay empty and everything else is.

**`audio.output.level` is for a meter that stays on**, a bar's: `{output, peak}`, the default output's id
and its peak since the sample before, measured on its monitor alone. It never records from an input, so
it may flow all the time without a microphone being opened.

Take it into an application with `yoke-compose add plugin https://github.com/yoke-project/yoke-plugin-audio@<tag>`.
Build it with `yoke-compose build`, and try it from `try/`.

Licensed under the Apache License 2.0.
