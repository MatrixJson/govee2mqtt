# Execution plan

Snapshot taken **2026-11-26**. Re-fetch before acting.

| Source | State |
|---|---|
| `origin/main`, `community-revival`, `upstream/main` | all at `6f5a844` |
| `extended/main` | `f0d699d`; 84 commits ahead of upstream (6 are merges), 1 behind |
| Upstream open PRs | 43 |
| Upstream open issues | 324 |

**How much was checked.** "Applies" below means git applied the patch without
conflict in a throwaway clone. **Nothing was compiled or tested.** Issue-to-fix
mappings come from reading issue text and code, not from reproducing bugs.

---

## Road to 1.0

No feature freeze (the owner, 2026-12-14, replacing one announced with the
forty-eighth). Getting fixes to users quickly is what this fork offers: each one
goes in and is released as soon as it is ready. 1.0 waits for this list.

- [ ] Owner runs the latest build daily at home (on 2026-12-14 they ran the
  35th, `2026.12.10.1336`, LAN only, with no problems reported).
- [ ] Two-step verification tried through the add-on's panel in Home Assistant.
- [ ] A move from wez's add-on checked on the final build. Read on 2026-12-14:
  every `unique_id` and topic pattern of wez `6f5a844` is still present; the
  one entity that goes away is the H7180's do-nothing light.
- [ ] No open report of a crash, a failed start or a lost entity.
- [ ] `docs/V1.md` read by the owner, linked from the README, and
  `docs/STATUS.md` brought up to date.
- [ ] Release titled 1.0, keeping the date-style version number (a lower number
  may not be offered to existing installs; not verified).

After 1.0, fixes are still released as soon as they are ready.

---

## Status: ninety-ninth pre-release

On 2026-12-31, fleshinachair/govee2mqtt-revived#96 by MatrixJson: the speeds of the
H1310 and H1370 leave the effect list of their light; one that is sent as an effect
still sets the speed. Changed on top: `State::device_set_fan_speed` sends "on" to a fan
not known to run, so the select and an effect do what the fan entity did. Their H1310
starts on a speed alone, but only its reports say so, and those need an account. The
web page has no control for the fan or its speed now.

---

## Earlier status: ninety-eighth pre-release

On 2026-12-31, fleshinachair/govee2mqtt-revived#95 by MatrixJson: a `fan` entity for the
H1310 and H1370 (`hass_mqtt/ceiling_fan.rs`), tried by them on one H1310. Changed on
top: it is named "Fan", because the light has the bare device name and Home Assistant's
voice control refuses a name that two entities share (read in its code, not tried).
A stopped fan does start at the speed picked: tried by them on 2026-12-31, on their
own build.

---

## Earlier status: ninety-seventh pre-release

On 2026-12-31, at the maintainer's suggestion, for fleshinachair/govee2mqtt-revived#87:
`service/off_watch.rs` times what a LAN lamp says after "off", to see whether it comes
back on right after a repeated one. Repeats came in on 2026-12-14 (a40822f); wez's
bridge sends "off" once. Not seen on a real light yet. It cannot show a lamp that goes
dark and never says so, as in the log of #87, where the H70A1 said it was on all along.
If the repeats turn out to wake it, send "off" once to that model.

---

## Earlier status: ninety-sixth pre-release

On 2026-12-31, from Cweatherington's log (fleshinachair/govee2mqtt-revived#87) and
jknysz's reports (#57, #93, #94): `State::switch_over_lan` goes on to the cloud when a
lamp still says it is on after three times "off" over the LAN, and the web page shows
what is on, what is missing and which white a light has. Neither was tried on a real
light or phone. Open: whether the H70A1 follows the cloud. If it does, remember that
such a lamp ignores the LAN, so that "off" does not take 5 seconds. Also open: the
`Music:` effects of the H6076 over the LAN (#91). Its style numbers are known now, but
the lamp drops off Wi-Fi when the Govee app sets music that way.

---

## Earlier status: ninety-fifth pre-release

On 2026-12-30, from jknysz's reports (fleshinachair/govee2mqtt-revived#57, #91, #92
and #93) and two pull requests by brianegge (#89, #90): a list instead of the table on
phones and tablets, sliders that ignore a touch that turns into scrolling, Missing on
the web page by the rule of the Status sensor, H6076 scenes over the LAN first, bar
switches for the H6046 (`light_bars.rs`) and LAN segments for the H61A2. The page was
tried in a headless Chrome with emulated touch, not on a phone. Open: the `Music:`
effects of the H6076 over the LAN, for which its style numbers are needed
(docs/MUSIC_MODE.md, "Mapping a new SKU").

---

## Earlier status: ninety-fourth pre-release

On 2026-12-29, after two reports of lights that come on or stay on by themselves
(fleshinachair/govee2mqtt-revived#87 and fleshinachair/govee2mqtt-revived#88): every
path that sends something was compared with wez's version, and nothing was found that
switches a light on unasked. A test now guards that for every model
(`a_device_that_is_only_watched_gets_nothing_but_questions`). `outside_changes.rs`
logs and counts lights that something else switched. A fade ends when the light is
switched off some other way. The cause of both reports is still unknown.

---

## Earlier status: ninety-third pre-release

On 2026-12-29: a late "off" of the Platform API no longer ends a scene that the
bridge has just started (`Device::keep_scene_through_late_off`), found by brianegge
(fleshinachair/govee2mqtt-revived#85). They also confirmed the H6602's scene, power
and brightness of the release before.

---

## Earlier status: ninety-second pre-release

On 2026-12-28: the H6602's scene (fleshinachair/govee2mqtt-revived#85, by brianegge),
and three fixes. `Device::regular_poll_updated` keeps the Platform API poll of a
device that is asked every minute: add any further such model there. `SceneCaps`
offers the scenes of one of Govee's lists while the other fails. A Platform API
state without the power is merged (`leaves_out_known_power`). The last two cases come
from govee2mqtt-extended; its commits are read up to `219fda0`.

---

## Earlier status: ninety-first pre-release

On 2026-12-27: `GOVEE_REPEAT_MISSED_COMMANDS`, off by default
(`service/account_commands.rs`). `LampCommand` in `service/lamp_command.rs` is now
the one type for whole-lamp commands. `docs/CONFIG.md` starts with a table of
problems and settings.

Before it could become the default: reports (`account_answers`) that show which
models answer by transaction. "On" is not repeated on purpose, although
homebridge-plugins/homebridge-govee#1370 has a lost "on" too.

---

## Earlier status: ninetieth pre-release

On 2026-12-27: four fixes that hold for more than one model, from comparing with
other Govee integrations. `service/mqtt_connect.rs` gives each connection attempt a
client of its own (from govee2mqtt-extended). `LampCommand` repeats any
whole-lamp LAN command once the status disagrees. `quirks::restarts_on_lan_power`
keeps power commands off the LAN for an H60A6 with the faulty firmware
(wez/govee2mqtt#747). `Device::expected_wide_segments_from` sends segment 17 and up
of any light with 17 to 32 listed segments as the app's own frame (wez/govee2mqtt#473
and #701). The weekly issue now lists the other projects' fixes too.

---

## Earlier status: eighty-ninth pre-release

On 2026-12-27: five models from what other Govee integrations found out
(lasswellt/govee-homeassistant, Kosztyk/govee_native, homebridge-govee).
`frame_switches.rs` holds switches that a device takes only as a frame through the
account (H7105/H7107 oscillation, wez/govee2mqtt#709; H7124 display). The H7026
reaches bulbs 17 to 30 with a 32-bit mask (wez/govee2mqtt#733), the H6022 and H612F
take music styles as a frame (wez/govee2mqtt#442), and the H7076 has 4 segments.
Held back: separate outlets on the H5160 and H5161, as nobody has confirmed which
switch is which socket.

---

## Earlier status: eighty-eighth pre-release

On 2026-12-27: a health check for the standalone image
(fleshinachair/govee2mqtt-revived#84): `govee health` asks `/api/health`
(`service/health.rs`). The H60A1 switches of the eighty-sixth are out again: they
did nothing on the owner's lamp (fleshinachair/govee2mqtt-revived#51).

---

## Earlier status: eighty-seventh pre-release

On 2026-12-24: `service/toggle_requests.rs`, one rule for every switch but the main
power: what was asked for is shown until the device confirms it, or for 25 s if it
says otherwise. The older amendments of cached reports stay, as other code reads
them. `show_unknown` (off by default) shows unknown instead of "Off".

Next, only with a tester: the same rule for the main power. On the Platform API it
has `pending_platform_control`, which holds one command, so that a brightness sent
right after "on" takes its place. A light switched on by a brightness or a colour
alone also shows "off" until the next poll, about 5 s later.

---

## Earlier status: eighty-sixth pre-release

On 2026-12-24: experimental panel and ring switches for the H60A1
(fleshinachair/govee2mqtt-revived#51), `UNTRIED_ELEMENT_SWITCH_SKUS`. If
konigjanos confirms them, ask for the `aa 30` packets that the lamp reports, so
that the switches can show its real state; if not, take the model out again.

---

## Earlier status: eighty-fifth pre-release

On 2026-12-24: a look back over the fixes, for causes that recur. Done: any light
that reports more than 110 is converted (`UNLISTED_BRIGHTNESS_SCALE`, noted per
source, reading only); `service/command_check.rs` compares power and brightness
commands with the next report and counts them in the problem report; one entry per
model in the quirk table, with a test (the H6159 and H610A had two; the H6159's
"broken Platform API" entry never took effect, and an owner has to say whether it
should); `EntityList::notify_state` goes on after an entity that fails; dropdowns
publish through `SelectConfig::show`, which clears them with `None`; the lessons
are rules in `CLAUDE.md` and, for contributors, `CONTRIBUTING.md`.

Next: about 17 fixes were for a state that flips back or goes stale after a
command, each with its own mechanism (`pending_platform_control`,
`set_element_toggle`, `set_floor_lamp_toggle`, `set_zone_toggle`,
`assume_ceiling_fan_toggle`, `commanded_fan_speed`, `assume_group_*`). Replace them
with one rule: keep what was asked until the device confirms it or a short time
has passed. Switches first, in a release of its own. In the same release, say
"unknown" where Govee has not told us: lights (`light.rs`), power switches and
humidifiers show "Off", and the humidifier also a target humidity that we made up
(`Humidifier::notify_state`). Home Assistant shows two buttons for a switch of
unknown state, so mention it in the notes.

---

## Earlier status: eighty-fourth pre-release

On 2026-12-24: skwash's H1310 (fork #82) and H7129 (fork #83) merged, which
settles wez#698. Added on top: a fan-only packet leaves the light alone, no table
entry for the H1370 (it would move its commands to AWS IoT untried), the H1310
keeps the bulb icon, and an H7129's mode falls back to the Platform API after ten
silent minutes (`Device::iot_work_mode`). A refused command logs Govee's reason if
it is plain words (`loggable_refusal`). Confirmed: segment batching on an H60A1
(fork #51) and the H6117 scale (fork #79). Open: the H60A1's panel and ring at the
same time. Asked konigjanos whether segment 13 is the panel, as on an H60A4
(wez#533); if not, try `33 30 <0|1> <on>` over AWS IoT, which the H1270 and H1250
take and which a protocol write-up lists for the H60A1's family. Also open: an
H6117 that ignores commands Govee accepts (fork #79).

---

## Earlier status: eighty-third pre-release

On 2026-12-24: segment commands were never batched in practice, as each waited
for its batch inside the per-device MQTT queue (`run_mqtt_dispatch_queue`). They
now join the batch and return; every other command for the device waits for it
(`State::segments_sent`). Reported by konigjanos (fork #51). Brightness alone is
batched too. Brightness scales (`BrightnessScale` in `device.rs`): the H6054
(fork #73) and H6117 (fork #79) come in two kinds, so a lamp of either is read as
a percentage until it reports more than 100, which is remembered in the cache.
H6054 brightness goes through the Platform API, the only route known to take a
percentage from both kinds. Open: KBarney99's H6117 read 24 after 40% was set,
which fits neither scale. Confirmed: iskiselev's H6079 works with the
eighty-second (fork #70).

---

## Earlier status: eighty-second pre-release

On 2026-12-23: H6079 segments over the LAN by default (`RgbicPtReal`; fork #70,
iskiselev's test of `lan_segments: H6079`: segments 2 and 3 changed at once and
the lamp's report agreed). They go through the same batch as cloud commands
(`SegmentRoute` in `state.rs`), so the new colour is assumed at once, On sends
white, and a missed command is sent once more, through the cloud if there is one.
The cloud is also used while the lamp or that part of it is off. Untried on the
lamp: brightness, the base, several segments in one request.

---

## Earlier status: eighty-first pre-release

On 2026-12-23: H619A and H619C get the brightness before the power-on for a
brightness alone and for a fade too (`Quirk::brightness_before_power_on`,
`brightness_goes_first`; fork #75). mnbf9rca saw the flash in both cases on an
H619C with the seventy-ninth's code. The H61C3 is left out: if it does not report
a new brightness while off, the power-on would wait five seconds.

---

## Earlier status: eightieth pre-release

On 2026-12-23: fork PRs 76, 77 and 78 from mnbf9rca. `Cargo.lock` security
updates; `sqlite-cache` replaced by `rusqlite` with the same file format
(`cache.rs`); `cargo audit` on pull requests (`audit.yml`). Added on top: a read
extends an entry on disk only once half its time has gone, not at every read.
Known: Purge Caches empties the file and no longer deletes it, so it does not
repair a corrupt one; and a purge or invalidation during a sign-in drops the
result of that sign-in. Upgrade tried by the author with an API key only.

---

## Earlier status: seventy-ninth pre-release

On 2026-12-23: fork PR 75 from mnbf9rca. H619A and H619C get
`explicit_power_on`, and a scene with a brightness sent over the LAN to such a
light that is known to be off goes brightness, power, scene
(`scene_brightness_first`), as power first flashed at the old brightness. Tried
by the author on both strips, not on an H61C3. Open: a brightness alone, or a
fade, from off still powers on first and may flash.

---

## Earlier status: seventy-eighth pre-release

On 2026-12-23: fork PR 74 from mnbf9rca, `extra_scene_models`: lights are also
offered the scenes of other models, labelled `Bonfire (H608B)` and sent over the
LAN only. Added on top: only lights on the LAN are offered them (Next Scene
stopped at the first one elsewhere), and `State::borrowed_scenes` keeps them in
memory for a day (5 minutes after a failure), as the list is looked up at every
state change. Known gap: a solid colour picked in the Govee app does not end the
name of a borrowed scene, as for a DIY scene.

---

## Earlier status: seventy-seventh pre-release

On 2026-12-23: H6079 segment commands that Govee accepted but the lamp's own
report shows it missed are sent once more (`segment_resend.rs`,
`Device::take_missed_segments`, `State::resend_missed_segments`; fork #70,
iskiselev's log: 14 "success" replies, segments 7, 13 and 14 still white).
Compared by "still shows what it did before", dropped after any other command
(control generation), 60 s, a scene, or the lamp or that part being off.
Brightness alone on an H6079 segment now goes through the batch as well. Untried
on the lamp.

---

## Earlier status: seventy-sixth pre-release

On 2026-12-23: H6054 brightness over IoT on the 20 to 254 scale
(`iot_brightness_to_send`; fork #73, pcmike; caused by the 2026-12-14 quirk,
inferred from 100 reading back as exactly 35%, untried on the lamp); fork PR 72
(Wueschli) merged: H60B0 scenes rewrapped as `5a <len - 1>`, also in the
fallback for unlisted `sceneType` 6 models; H6079 segments follow base and
pillar (`Device::segment_wake`; fork #70, iskiselev, who does not want the
"only one segment" option).

---

## Earlier status: seventy-fifth pre-release

On 2026-12-21: three H6079 segment fixes after iskiselev's test of the 74th
(fork #70): cloud segment commands are remembered (`assume_cloud_segments_*`),
14 segments (quirk `segment_count_override`), segments read Off while the lamp
is off. Off and On confirmed working by them. Fork #69 (evilpig): waiting for
their tank to run empty.

---

## Earlier status: seventy-fourth pre-release

On 2026-12-21: H6079 segments (fork #70, iskiselev): `aa a5` pages read for the
H6079 like the H2800's, published on the segment lights, Off sends black and On
on a black segment sends white (`Device::segment_color_to_send`; black through
the Platform API untried). Reply on fork #69 (evilpig, H7145 tank) posted.

---

## Earlier status: seventy-third pre-release

On 2026-12-21: the H7145 Tank Empty binary sensor from the `aa 17 00 <flag>`
status frame (`01` empty, `00` water; `NotifyTankWater` in ble.rs, H7145 only),
asked once a minute over IoT (`State::poll_tank_water`); fork #69, evilpig,
packets from their attachments, untried by us. Their platform MQTT timeouts
(mqtt.openapi.govee.com) are not ours to fix. FAQ for the H60A1 corrected with
baudneo's result (fork #68, closed by them).

---

## Earlier status: seventy-second pre-release

On 2026-12-20: the H6079 base and pillar switches read their state from the
`aa 41 <flags>` status report (bit `0x20` base, `0x40` pillar; frames from
iskiselev's debug log, fork #65), for the H6079 only; untried on the lamp. FAQ
entry for the H60A1 that leaves a Wi-Fi network blocked from the internet (fork
#68, baudneo).

---

## Earlier status: seventy-first pre-release

On 2026-12-20: kaisengit's pull requests 66 (H16B0 bar segments numbered from
the top) and 67 (`docs/PROBING.md` and the probe scripts in `scripts/`; their
skill file in `.claude/skills/` was left out, so that nothing from outside
loads into our sessions on its own). kaisengit confirmed 62, 63 and 64 on their
lamps (fork #44). Fork #65 (iskiselev, H6079 base and pillar toggles): Govee
reports no state for them; asked for debug logs of the Govee app's toggles.

---

## Earlier status: seventieth pre-release

On 2026-12-20: `lan_scenes_only` and Sunrise (code 0) over the LAN (fork #60,
smint86), the `scene-applied` event (fork #59, smint86), the IoT drop handling
(`service/iot_drops.rs`, `State::note_iot_disconnect`; fork #61, peas), and
kaisengit's pull requests 62 (ripple flow rate), 63 (H16B0 segments) and 64
(Vibrant), all merged and untried by us. Fork #58 (H70D2 DIY scenes): Govee
lists no NBM effects for that model, so nothing to fix; waiting for dadino's
GTA test.

---

## Earlier status: sixty-ninth pre-release

On 2026-12-18: a silent device's Status is republished once so that it reads
Missing (`State::report_if_missing`, `Device::missing_report_due`; fork #57,
crameyg; untried on a lamp). Not covered: a light unpowered since before a
restart (nothing in the run has seen it answer; the cloud can report it online),
to look at separately. #53 closed after theohmman confirmed the H6099 Screen
Sync select. #45 waiting for a log taken after the restart.

---

## Earlier status: sixty-eighth pre-release

On 2026-12-17: Screen Sync select for the H6099 (fork #53): four frames
`33 05 00 <game> <area> 64 00 02` from praxis88 (lasswellt/govee-homeassistant#241),
sent over IoT, optimistic state; untried on a lamp. The 67th (segments of one
colour in one cloud request, fork #51) is out and not yet announced on #51.

---

## Earlier status: sixty-seventh pre-release

On 2026-12-17: segment commands for a light that goes through Govee's cloud are
gathered for 0.15 s and sent as one request per colour (`segment_batch.rs`,
`State::batch_cloud_segment`; fork #51, offered to konigjanos, who said yes;
untried on a lamp). The H60A1 does not take the H2800's LAN segment form, so
its LAN form is still unknown. Open: fork #53 (H6099 video mode): theohmman
signed in and found no frames in the log; praxis88's four frames for part/all
and game/movie are in lasswellt/govee-homeassistant#241, unverified.

---

## Earlier status: sixty-sixth pre-release

On 2026-12-17: Segments Over the LAN setting (fork #51, an H60A1 whose log
showed every segment going through the cloud; the lamp's LAN form was a guess
from the H2800, so it is opt-in per model). Tried by konigjanos: the commands
were sent and the H60A1 did not react, so its LAN form is still unknown. Offered
them one cloud request per colour for segments of the same colour; not built.

---

## Earlier status: sixty-fifth pre-release

On 2026-12-17: Prefer LAN Scenes setting (fork #54, from smint86's wez#754,
rewritten onto our scene path; untried on a lamp) and a five-minute wait after a
failed Platform API poll (fork #55, cause there unconfirmed). Replies posted on
#53 (H6099 video mode needs the account sign-in; asked for reports in each
mode), #54 and #55 (asked for log lines). Open: credit comment on wez#754,
issue 51 waiting for konigjanos, issue 45 for the raw leak event.

---

## Earlier status: sixty-fourth pre-release

On 2026-12-16: H16B0 Gradient switch from kaisengit (fork #52), merged as
submitted. Their next pull requests are expected one at a time: Vibrant, the 17
H16B0 segments, ripple flow rate. Open: issue 51 waiting for konigjanos; issue
45 waiting for the raw leak event.

---

## Earlier status: sixty-third pre-release

On 2026-12-16: H60B0 part lights follow the lamp's rule for a third light, from
kaisengit's six-order test (fork #44). kaisengit is preparing pull requests one
at a time, starting with the H16B0 Gradient switch. Open: issue 51 (H60A1 panel
and ring) waiting for konigjanos's report; issue 45 waiting for the raw leak
event.

---

## Earlier status: sixty-second pre-release

On 2026-12-15: H60B0 part lights follow a whole-lamp white; shared segment-frame
code from infy1995 (fork #49). kaisengit tested the 60th on all three lamps:
parts, Effect Speed and group on/off work. Open: the H60B0 "two lights at a
time, the one on longest goes off" rule, waiting for kaisengit to confirm; fork
#50 (scene type framing, infy1995) taken at the user's request; issue 45
waiting for the raw leak event.

---

## Earlier status: sixty-first pre-release

On 2026-12-15: IoT control is off for the H6052 (fork #48, LiveForToday; the
entry was ours, from 92b4ee7). Waiting for reports on brightness and colour.
Issue 45: the leak sensor's events reach the bridge; waiting to hear what
Moisture shows.

---

## Earlier status: sixtieth pre-release

On 2026-12-15: a fade carries on when a lamp does not confirm a step in time
(revived#44, kaisengit's slow H16B0). Waiting for kaisengit to try it, and to
try the part lights and effect speed from the 58th and 59th.

---

## Earlier status: fifty-ninth pre-release

On 2026-12-14: experimental part lights for the H16B0, H60B0 and H7025 from
kaisengit's fork (revived#44), added disabled. Waiting for kaisengit to try
them. Not ported from that fork: the ripple flow rate, painting, the gradient
switch and resetting parts when the whole lamp is set.

---

## Earlier status: fifty-eighth pre-release

On 2026-12-14: effect speed (wez#190), built on wez#724 and kaisengit's fork,
not yet tried on a lamp. Next: the lamp parts for H16B0, H60B0 and H7025 as
experimental entities, for kaisengit to test (revived#44).

---

## Earlier status: fifty-seventh pre-release

On 2026-12-14: a moisture binary sensor for leak sensors, driven by the probe
readings in their event metadata (revived#45). Whether the H5059's events reach
the bridge is not yet known.

---

## Earlier status: fifty-sixth pre-release

On 2026-12-14: a group's light entity switches it off with the power switch
(it sent brightness 0, which Govee raises to 1), and the bridge keeps the
colour, white temperature, brightness and effect last asked of a group.

---

## Earlier status: fifty-fifth pre-release

On 2026-12-14: groups take white temperature (Govee names the capability
without the "K" there), devices nothing describes get no entities (revived#46),
and the H5059's event is named Leak (revived#45). A wet or dry sensor for it
waits on what its event reports.

---

## Earlier status: fifty-fourth pre-release

On 2026-12-14: five fixes. A scene set from Home Assistant is published at once,
LAN power commands are sent again when unconfirmed, fades keep to their length,
and H16B0 and H60B0 scene framing (kaisengit, revived#44; not tried by us).

---

## Earlier status: fifty-third pre-release

On 2026-12-14: the web page has None in its effect menu and a white temperature
slider. The owner saw neither None there nor a way to white in the
fifty-second. 739 tests; neither change seen in a browser.

---

## Earlier status: fifty-second pre-release

On 2026-12-14: a light's effect list starts with None, which ends the effect.
The owner confirmed on their own setup that the fifty-first gave their DreamView
group its effects back (112, from one). 739 tests.

---

## Earlier status: fifty-first pre-release

On 2026-12-14: a DreamView group offers all its effects again. Their `paramId`
is 0, so the de-duplication added in the forty-third kept only the first
(fork issue 41). 738 tests.

---

## Earlier status: fiftieth pre-release

On 2026-12-14: an IoT status with only a mode no longer makes the cached power
and colour current (florianhorner/govee2mqtt-extended#79). 737 tests.

---

## Earlier status: forty-ninth pre-release

On 2026-12-14, after reading through the code added since the 44th: a stored
music report is no longer applied again each time the device list is fetched,
which put back an old Music Sensitivity. 734 tests.

---

## Earlier status: forty-eighth pre-release

On 2026-12-14: gave the H6054 a quirk so that it is controlled over IoT
(wez#403; asked about on the forum). Feature freeze for 1.0 from here.

---

## Earlier status: forty-seventh pre-release

On 2026-12-14: added read-only H7180 rice cooker sensors
(govee2mqtt-extended#77). Extended pull requests not taken: 74 (dump-devices;
command line only, and redacts a list of known keys), 76 (we have our own fix),
81 (Purge Caches keeps the sign-in here).

---

## Earlier status: forty-sixth pre-release

On 2026-12-14: added the Video Mode switch to the H605C (frame from
govee2mqtt-extended#75; only the frame, not that change) and the DreamView
one-click steps from wez#773 (applied to this fork's parser, with two fixes of
our own). The weekly watch now lists Extended's pull requests and wez too.
Not looked into: Extended pull requests 74 (dump-devices), 77 (H7180 rice
cooker), and wez#754's later commits.

---

## Earlier status: forty-fifth pre-release

On 2026-12-14: merged fork PRs 36, 37, 38 and 39 (infy1995; H2800 music
sensitivity read back, music style restart after a desk change, desk colour
temperature read back, gradient asked during a scene). infy1995 confirmed that
an off H2800 wakes on a music style or scene sent over LAN. Open: fork issue 40
(custom DIY scenes; the reporter's log shows no API key); wez#773 unread; weekly
Watch Extended first run 2026-12-14.

---

## Earlier status: forty-fourth pre-release

On 2026-12-13: merged fork PRs 33, 34 and 35 (infy1995; required rgb for music
effects, music style named from the lamp's report, H2800 styles over LAN with a
live sensitivity). Untested: whether an H2800 that is off wakes when an effect
(music or scene) is sent over LAN, as effects send no separate power-on. Open:
wez#773 unread; weekly Watch Extended first run 2026-12-14.

---

## Earlier status: forty-third pre-release

On 2026-12-13: merged fork PR 32 (infy1995; the third commit of PR 31, which
drops duplicate scene names from effect lists). An automation that names a
removed scene still plays it; an Allowed Effects entry for it does not.
Commented on wez#767 and wez#771 (diy-scenes "devices not exist"). Open:
wez#773 unread; weekly Watch Extended first run 2026-12-14.

---

## Earlier status: forty-second pre-release

On 2026-12-12: merged the first two commits of fork PR 31 (infy1995; H2800
scenes over the local network first, and the scene variant lookup). The third
commit (drop duplicate scene names from every effect list) is left out: it
changes what existing automations pick. PR 31 stays open for it. Open: wez#773
unread; weekly Watch Extended first run 2026-12-14.

---

## Earlier status: forty-first pre-release

On 2026-12-12: merged fork PR 30 (infy1995; a scene restarts about a second
after an H2800 desk light change). Open: wez#773 unread; weekly Watch Extended
first run 2026-12-14.

---

## Earlier status: fortieth pre-release

On 2026-12-12: merged fork PR 29 (infy1995, H2800 Ambient/Wall/Desk lights over
LAN; existing switches and segment lights keep their IDs, disabled by default
only on new installations). The merge was resolved by hand in `hass.rs`: their
`apply_light_command` wraps our `run_light_command`, which keeps the assumed
on/off of groups. Open: wez#773 unread.

---

## Earlier status: thirty-ninth pre-release

On 2026-12-12: groups made in the Govee app get an assumed on/off (the last
command sent) so their light and page tile can switch off again; untried on a
real group. Fork PR 29 (infy1995, H2800 zone lights) under review. Open:
wez#773 unread.

---

## Earlier status: thirty-eighth pre-release

On 2026-12-12: merged fork PR 28 (Locoxella, H6054 Video Mode frame) and PR 23
(infy1995, H2800 per-segment colours, groundwork for zone lights that must
keep the existing zone switch IDs). Open: fork #25; wez#773 unread.

---

## Earlier status: thirty-seventh pre-release

On 2026-12-11: merged fork PR 18 by wi1k1n (H2800 hardware settings and motion
controls; its IoT merge now skips re-stamping the cached light state for
packets without light state, for every device). Diff read in full; tried by its
author on one H2800 only. Open: fork #23 (waits on #18, now merged, needs a
rebase check), #25; wez#773 unread.

---

## Earlier status: thirty-sixth pre-release

On 2026-12-11: Tap-to-Run commands get a fresh `transaction` ID on every run
(wez#772 by AnthonyJZuniga, plus a no-panic guard); untried on real shortcuts.
Open: fork #18, #23, #25; wez#773 (DreamView steps in one-clicks) unread.

---

## Earlier status: thirty-fifth pre-release

On 2026-12-10: sync boxes get an HDMI Input select (wez#479, wez#588; untried on a
real box); the H7171 kettle's repeated `sta` key no longer drops its cloud
status; H6054 brightness mapped as the H6104's; H7073 colour quirk. Ideas still
unbuilt from lasswellt/govee-homeassistant: H60A6 LAN power-off reboot on
firmware 1.00.48, H605B/H6099/H66A0 DreamView quirks, H2A41 movie mode (no
evidence). Open: fork #18, #23, #25, #26.

---

## Earlier status: thirty-fourth pre-release

On 2026-12-10: the Status sensor no longer publishes the times a device was read,
which made Home Assistant store a new set of attributes on every poll
(wez#758); merged fork #27 (H1270 switches flipping back). Open: fork #18 (H2800
settings and radar, changes asked for), fork #23 (H2800 segment colors, held
until #18 is in), fork #25 and #26 (waiting for the reporters).

---

## Earlier status: thirty-third pre-release

On 2026-12-09: the tile beside a name on the web page switches the device on
and off (suggested in fork #25). Open: fork #18 (H2800 settings and radar,
changes asked for), fork #23 (H2800 segment colors, held until #18 is in), fork
#12 and #26 (waiting for the reporters), fork #25 (waiting for the test
version).

---

## Earlier status: thirty-second pre-release

On 2026-12-09: web page labels Bluetooth-only devices and groups and shows a
colour temperature in the tile; the problem report and startup log describe a
Bluetooth-only device as the bridge sees it (fork #25). Open: fork #18 (H2800
settings and radar, changes asked for), fork #23 (H2800 segment colors, held
until #18 is in), fork #12 and #26 (waiting for the reporters), fork #25
(waiting for the test version).

---

## Earlier status: thirty-first pre-release

On 2026-12-09: Govee began answering the scene list of group devices with
`"msg": null` (wez#760); the reply is now read, and a failed scene list no
longer drops the rest of the device. Open: fork #18 (H2800 settings and radar,
changes asked for), fork #23 (H2800 segment colors, held until #18 is in), fork
#12 (waiting for the reporter), fork #25 (waiting for the test version).

---

## Earlier status: thirtieth pre-release

On 2026-12-08: merged fork #21 and #22 (H2800 scene code 0; scene parameters over
LAN), and preferred Govee's own key for translated option names (wez#645). Added
a weekly list of what is new in govee2mqtt-extended
(`scripts/watch-extended.sh`). Open: fork #18 (H2800 settings and radar, changes
asked for), fork #23 (H2800 segment colors, held until #18 is in), fork #12
(waiting for the reporter).

---

## Earlier status: twenty-ninth pre-release

On 2026-12-07: merged fork #19 (scene picked in the Govee app; confirmed on the
H2800 only) and fork #20 (2FA code entered on the web page; its author is to try
it through Home Assistant ingress). Open: fork #18 (H2800 settings and radar,
changes asked for), fork #12 (waiting for the reporter).

---

## Earlier status: twenty-eighth pre-release

On 2026-12-07: merged fork #17 (H607C, H60B0, H60B2 color after power-on) and
removed the H6104 color trials, which the strip ignores over AWS IoT (fork #13,
closed). Confirmed by testers: the H1250 switches (fork #16, closed) and the
late-added lamp (fork #14, closed). Open: fork #18 (H2800 settings and radar,
changes asked for), fork #19 (scene picked in the Govee app, to review), fork
#12 (waiting for the reporter). A debug build is reported to fail on a
`supportEnc` field in `deviceSettings`; release builds are not affected.

---

## Earlier status: twenty-seventh pre-release

On 2026-12-05: H6104 color is sent as the strip's own `33 05 02` frame over AWS
IoT `ptReal`, after a power frame, as a trial; waiting for the reporter (fork
#13). Color temperature still goes as `colorwc`, which the strip ignores. If
color works, the next step could be reading it back from `aa 05 02`.

---

## Earlier status: twenty-sixth pre-release

On 2026-12-05: H1250 main light and ring switches are sent over AWS IoT, as a
trial; waiting for the reporter (fork #16). The H6104 reporter found over BLE
that the strip takes color as a `33 05 02` frame, and suggests sending it over
AWS IoT `ptReal` (fork #13); not yet done.

---

## Earlier status: twenty-fifth pre-release

On 2026-12-05: merged fork #15 (H2800 lighting, by wi1k1n). The author tested it
on their bar. Asked them to have zone and gradient values set over LAN confirmed
in their second PR (settings and radar). The H6104 reporter found that the strip
ignores color sent over AWS IoT (fork #13); the twenty-fourth's change is still
in and could be removed. Not yet looked into: fork #16 (H1250 element toggles).

---

## Earlier status: twenty-fourth pre-release

On 2026-12-05: H6104 color and color temperature are sent over AWS IoT, as a
trial; waiting for the reporter (fork #13). Their other results: power-on
brightness works, and AWS IoT reports the strip's color as zero.

---

## Earlier status: twenty-third pre-release

Published as 2026.12.05.1406. Afterwards the H6104 reporter confirmed the
twenty-second's AWS IoT fix on the device (fork #13, closed); say so in the next
release notes. Asked them what AWS IoT reports as color (the Govee app can set
it, the Platform API cannot) and to test brightness at power-on.

On 2026-12-05: a device the Platform API describes only after registration is
published to Home Assistant again (fork #14). Tests pass; not tried with a real
lamp. Paulo reported `api_available: false` still after about 25 minutes, which
the 10-minute discovery and 15-minute cache do not explain; asked about it.
Paulo is to send a PR for fork #11.

---

## Earlier status: twenty-second pre-release

On 2026-12-05: H6104 brightness that arrives over AWS IoT is converted too
(fork #13). The reporter confirmed the twenty-first pre-release's Platform API
fix; the AWS IoT one is untried on the device. The same reporter says the H6104
ignores color and color temperature even when sent straight to Govee (wez#756;
they are testing why), and that it came back at its own brightness after a power
cycle (asked for a test).

---

## Earlier status: twenty-first pre-release

On 2026-12-05: H6104 brightness reported by the Platform API (20 to 254) is read
back as a percentage (wez#756). Tests pass; not tried on an H6104. The open
items under the twentieth still stand, except that wez#756 now has the
reporter's measurements and this fix.

---

## Earlier status: twentieth pre-release

On 2026-12-05: merged fork #7 (H706A/B/C local control, cloud power fix); ported
wez#757 (H60A6 white range); added opt-in `lan_offline_unavailable` (fork #12)
and an add-on message for "Service not enabled" (fork #10, closed). Tests pass.
Neither the new setting nor H706 has been tried here.

Open:

* Fork #9 (wi1k1n, H2800): not merged. The motion settings readback is rejected
  on a second unit, and a default schedule can overwrite the app's. Asked to fix
  and to consider splitting.
* Fork #11 (Paulo): color lost when a LAN lamp powers on. Accepted their offer
  to send a pull request.
* Fork #12: waiting for a try of the new setting.
* On one setup an H6062 stopped answering on the LAN for under two hours, around
  the time a brightness change was sent from the web page, and returned without
  a restart of the add-on. An H607C there also drops out. Cause not established.
* H60B0 section control (wez#441): not started. See fork #5.
* wez#756: H6104 brightness above 100; asked for the device's metadata.
* Upstream pull requests worth a look, not requested: wez#755 (confirm LAN
  commands in the background), wez#754 (prefer LAN scenes).
* The web page loads its scripts from unpkg.com. Bundling them was offered, not
  accepted.

---

## Earlier status: nineteenth pre-release

On 2026-12-04: choosing a color on the web page did nothing through Home
Assistant ingress; fixed, with effect names sent in the query, and web files are
now revalidated by the browser. Tests pass. On the eighteenth, on/off and the
effect picker were reported working on an H6062; the color fix has not been
tried on an installation.

Open:

* On one setup an H6062 stopped answering on the LAN for under two hours, around
  the time a brightness change was sent from the web page, and returned without
  a restart of the add-on. An H607C there also drops out. Cause not established.
* Fork #7 (erikpendragon, H706A/B/C local control and a cloud power fix) is a
  draft. The review points are addressed in `5d367ba`; reviewed by reading only.
* H60B0 section control (wez#441): Paulo confirmed the LAN frames on their lamp
  and offered to test. Not started. See fork #5.
* Upstream pull requests worth a look, not requested: wez#755 (confirm LAN
  commands in the background), wez#754 (prefer LAN scenes).
* The web page loads its scripts from unpkg.com. Bundling them was offered, not
  accepted.
* Offered to the user, not accepted: show a lamp the bridge has not found as
  unavailable.

---

## Earlier status: eighteenth pre-release

On 2026-12-04: the web page has a brightness slider and an effect picker, using
the same effect list as Home Assistant.

---

## Earlier status: seventeenth pre-release

On 2026-12-03: the web page's device list has icons, a state line and status in
words. Tests pass; checked in a browser with stand-in data only.

---

## Earlier status: sixteenth pre-release

On 2026-12-02: Paulo Silveira's fragmented music dialect (fork #8) is merged,
and the H61E5 has a built-in count of 12 segments. Tests pass; the segment
count is not confirmed with this build.

---

## Earlier status: fifteenth pre-release

On 2026-11-28: commands, polling and the follow-up poll use the Platform API
while AWS IoT is disconnected, and `segment_counts` (`GOVEE_SEGMENT_COUNTS`)
corrects a light's number of segments. Tests pass; neither is confirmed on
hardware.

Not helped by a segment count: wez#473 and #733 (segments from 17 up change the
whole string) and #701. Not known: whether Govee accepts segment numbers beyond
the count it reports.

---

## Earlier status: fourteenth pre-release

On 2026-11-28 the other forks of wez/govee2mqtt were scanned for changes never
offered upstream. Adapted, with their authors on the commits: unreadable IoT
frames and a Home Assistant broker outage ending the IoT loop (phischl), a
sign-in refused in the reply body (MatrixJson), a snapshot replacing a scene of
the same name (bsaverino), IoT for H6004, H6008, H6009 and H612B (BrianCompau),
and rounded LAN read-backs (kk-sonata). Tests pass; none is confirmed on
hardware here.

Seen and not taken, to revisit if someone with the device or symptom appears:

* A power-off sent just after a scene can be undone by the scene finishing
  (sabsteef/govee2mqtt@d43050489).
* Bundled SQLite was affected by RUSTSEC-2026-0459, which needs a crafted
  database and WAL file in the cache directory. Done in the eightieth
  pre-release.
* Features: H7105 fan modes (lsjohnston626), H7129 purifier (skwash), H5192
  meat thermometer (IamTheLoki), brightness-only segments (Felix-Chaos).

---

## Earlier status: thirteenth pre-release

fleshinachair/govee2mqtt-revived#6: H60B2 music palette profiles. Only Bloom was
re-checked on the lamp with the classic frames, sent by hand.

On this build the owner reported effects working on their H607C (LAN only, no
API key, Wi-Fi software 1.03.08), which confirms the twelfth's H607C fix.

Reported by others since (2026-11-27): Paulo confirmed Rhythm and Stippling on
the H60B2 and found no working form for H6020 LAN scenes; a reporter on
wez/govee2mqtt#551 confirmed `offline_unavailable` going unavailable (return not
yet tested) and a 121-entity migration; another on wez/govee2mqtt#737 runs it on
a Raspberry Pi, and later (2026-11-28) that every Tap-to-Run shortcut works
after purging the cache.

## Earlier status: twelfth pre-release

fleshinachair/govee2mqtt-revived#5 from Paulo Silveira: scene framing for the
H607C and H60B0, found by sending hand-built frames to their lamps. The owner is
to check effects on their H607C with this build. The H6020 uses another layout
and is untried. Paulo also confirmed fleshinachair/govee2mqtt-revived#1 on a real
two-step verification account; a first sign-in from an empty cache and token
expiry remain untested.

## Earlier status: eleventh pre-release

The web page reads Home Assistant's theme through ingress. Checked in a headless
browser against a stand-in parent page. The owner has since confirmed it works in
their Home Assistant (on the thirteenth).

## Earlier status: tenth pre-release

Adds a theme picker to the web page. Checked in a headless browser against
mock data, not inside Home Assistant.

## Earlier status: ninth pre-release

The first outside contribution: fleshinachair/govee2mqtt-revived#1 to #4, from
Paulo Silveira, who offers to test on a real two-step verification account.

The owner then reported that an effect chosen on their H607C did not match what
the lamp showed. The twelfth pre-release addresses this.

## Earlier status: eighth pre-release

Adds devices found after startup to Home Assistant. The owner saw a light left
unavailable on the seventh, which otherwise worked, and is to check the fix.

## Earlier status: seventh pre-release

Adds the web page inside Home Assistant (ingress) and a list of devices to
ignore. The owner is to check both; ingress has never run on a real Home
Assistant.

## Earlier status: sixth pre-release

Every open upstream issue is sorted in `docs/STATUS.md`. The sixth carries all
the work that could be done without the device; none of it is confirmed on
hardware. What is left there needs someone with the device or account.

## Earlier status: fifth pre-release

The fifth changes only how releases are numbered, to `YYYY.MM.DD.HHMM`. Home
Assistant did not offer the fourth to someone on the third, as both were made on
the same day and it does not order the commit hash. The owner confirmed the
fifth works.

Prepared on 2026-11-27. The owner ran the third pre-release,
`2026.11.27-6d5c4d04`: after a Home Assistant restart every light stayed
unavailable, because that Home Assistant announces itself on `hass/status`.
The fourth listens there too; the owner has yet to retest it. What it contains
is in `RELEASE_NOTES.md`; what is and is not fixed is in `docs/STATUS.md`.

## Earlier status: second pre-release

Published on 2026-11-26 as `2026.11.26-9d98b62e`: everything in the first
pre-release (`2026.11.26-dd7edbbb`), the Phase 3 fixes ticked below, seven
Phase 2c features and the outage fallback for #76. The tests and image builds
passed on Linux. Nothing has run on real hardware.

A LAN check from the development PC found no replies. That PC's firewall has
block rules for the program, so it says nothing about the lights.

- [x] Fork renamed to `govee2mqtt-revived`, Issues enabled
- [x] First and second pre-releases published
- [ ] Owner installs the second one on a real Home Assistant, migrating from
  wez's add-on, and works through `TESTING.md`
- [ ] Invite testers
- [x] Owner decides on #698 (see 2c)

### To release again (each push needs the owner's go-ahead)

1. Push `community-revival` and wait for the tests to pass.
2. Update `RELEASE_NOTES.md` and `addon/CHANGELOG.md`.
3. Fast-forward `main` and push it. This publishes the standalone image.
4. Tag from `main` (Git Bash):

   ```sh
   TAG=$(TZ=UTC0 git show -s --format=%cd --date=format-local:%Y.%m.%d.%H%M)
   git tag "$TAG"
   ./scripts/apply-tag.sh
   git commit -am "Tag $TAG"
   git push origin "$TAG"   # wait for the whole workflow to succeed
   git push origin main     # only then advertise the version
   ```

   Do not use `scripts/tag-release.sh` for now: it needs Docker and regenerates
   `addon/CHANGELOG.md`, replacing the hand-written entry.
5. Create a GitHub release for the tag. Links in a release body must be
   absolute.

## Needs manual review

- 2FA login, Tap-to-Run and every device behaviour: nothing has been run against
  a real Govee account or hardware.
- The migration guide's entity claims come from comparing `unique_id` formats
  and the enumerator in code, not from a live Home Assistant.
- The test and release workflows have passed. The pull-request add-on build
  and `no-response.yml` have never run.
- Tests that build an MQTT client must not drop it: that hangs on Windows GNU
  builds (`ManuallyDrop` in `service/hass.rs`).
- #739 invalidates the account login when the shortcut call returns 401. If
  Govee rejects only that endpoint for an account, this causes repeated logins.
  Watch tester logs, especially on 2FA accounts.
- #722 treats only a 400 as "no scenes". After any other error the scenes of the
  other list are offered. Such a partial list is asked for again, and never
  replaces a whole one.
- #723: replacing a dead IoT client destroys the old mosquitto client. That has
  not run on Linux or against AWS. Its TLS test, which asserts how
  libmosquitto behaves, passes on Windows and Linux.
- #716: only the H6022 scene prefix is reported as hardware tested.
- #730: a broker outage over 5 minutes exits the bridge; it needs Watchdog or a
  restart policy.
- #697: the add-on's `webui` link is still fixed to port 8056.
- Nothing added after the first pre-release has been tried on hardware,
  against Govee's cloud, or on Linux. The riskiest: #693 (new cloud MQTT
  connection), #717 (energy counter bookkeeping), #752 (raw frames to H6061 and
  H6066, the latter untested even by the author), #690 (no captured "video off"
  frame).
- #693, #717, #726 and #752 were changed while porting; see their commit
  messages.
- The #712 fix assumes a toggle command worked. Changes made in the Govee app
  are not seen.

---

## Phase 0: working baseline (done)

Verified on `6f5a844` with no source changes, on native Windows with MSYS2 and
the GNU toolchain (Rust 1.100.0). Commands are in `CLAUDE.md`. Linux behaviour
is not verified locally; CI is the check for it.

- [x] `cargo check`
- [x] `cargo test`: 31 passed, 0 failed
- [x] `cargo clippy --all-targets`: 26 existing warnings, no errors (12 large
  `Err` variant, 10 needless borrow, 2 manual checked division, 1 loop counter,
  1 `sort_by_key`)
- [x] `cargo fmt --all -- --check`: clean
- [x] Commit `CLAUDE.md` and `next_step.md`

---

## Phase 1: cherry-picks from `extended/main`

### What you get

- 9 `.expect("device to exist")` panics removed; MQTT loop exit now returns 1 so
  HAOS restarts the add-on (#617, #618)
- 2FA login, verification-email request, v2 login, current app version
- Redaction of authenticated response bodies; lockfile security bumps
- H60B0 quirk (the only new SKU quirk in `extended`)
- Fan platform for fans and purifiers (H7124-specific handling)
- Scene next/previous buttons, scene catalog, scene persistence during animation
- Empty `supported_color_modes` fix; effect disable and allow-list options
- LAN retry bounds and per-device circuit breaker
- IoT work mode, music sensitivity, LAN music palettes (H607C, H6020, H60B0)
- Command-topic and route registry; device status badges in the web UI
- Real request UUIDs on Platform API calls
- Test functions go from 31 to 363 (`extended` reported 362 passing on default
  features and 363 with all features)

### Method

`extended/main` already contains everything in `upstream/main`: upstream's one
extra commit, `6f5a844`, is patch-identical to `extended`'s `645ddca`.

32 commits, in this order. With the helper below, all 32 applied with no manual
edits. The result differed from `extended/main` under `src/` only in two test
comments, one doc-comment typo, and one test name.

The helper takes only product paths (`src/`, `test-data/`, `assets/`, Cargo
files, add-on options, the 2FA test harness). It leaves docs, fork CI, branding,
and release metadata alone. It runs the commit gate before each commit.

**Order matters. Do not reorder or skip** without re-testing.

<!-- helper:start -->
```bash
KEEP='^(src/|test-data/|assets/|Cargo\.(toml|lock)$|addon/run\.sh$|addon/translations/|addon/config\.yaml$|scripts/(test_)?live_2fa\.py$)'
GATE=${GATE:-'cargo check && cargo test && cargo clippy --all-targets'}

# pick <sha> [ours|theirs|-] [upstream refs]
pick() {
  local sha=$1 opt=${2:--} refs=${3:-} f rc
  if ! git diff --quiet || ! git diff --cached --quiet; then
    echo "STOP: tree not clean"; return 1
  fi
  [ "$opt" = - ] && opt=
  git cherry-pick -n ${opt:+-X "$opt"} "$sha" >/dev/null; rc=$?
  [ $rc -le 1 ] || { echo "STOP $sha: cherry-pick failed ($rc)"; return 1; }
  { git diff --name-only HEAD; git diff --name-only --diff-filter=U; } | sort -u | grep -Ev "$KEEP" |
    while IFS= read -r f; do
      if git cat-file -e "HEAD:$f" 2>/dev/null; then
        git restore --source=HEAD --staged --worktree -- "$f"
      else
        git rm -rfq --ignore-unmatch -- "$f"; rm -f -- "$f"
      fi
    done
  if [ -n "$(git diff --name-only --diff-filter=U)" ]; then
    echo "STOP $sha: resolve by hand, git add, then: finish_pick $sha '$refs'"; return 1
  fi
  if git diff --cached --quiet; then echo "empty $sha"; return 0; fi
  finish_pick "$sha" "$refs"
}

# finish_pick <sha> [upstream refs]: gate, then commit what is staged
finish_pick() {
  if ! eval "$GATE"; then
    echo "STOP $1: gate failed. Fix, git add, then: finish_pick $1 '$2'"; return 1
  fi
  git commit -q -C "$1" &&
    git commit -q --amend --no-edit \
      --trailer "Cherry-picked-from: florianhorner/govee2mqtt-extended@$1" \
      ${2:+--trailer "Refs: $2"} &&
    echo "ok $1"
}
```
<!-- helper:end -->

Paste the helper into a shell, then run one batch at a time. Chain with `&&` so
a stop halts the batch. After each batch, run `cargo fmt --all -- --check` and
`cargo test --all --all-features`.

Git often prints `error: could not apply ...` for conflicts in excluded docs
files. The helper discards those. Act only on a `STOP` line.

<!-- picks:start -->
- [x] **A. Crash fixes and H60B0**

```bash
pick f41ac85 &&                                   # H60B0 quirk
pick 261eb48 - "wez/govee2mqtt#617, wez/govee2mqtt#618"   # panics, exit(1)
```

- [x] **B. Scene cycling and lint cleanup**

```bash
pick 0666c35 &&          # scene quick-cycle
pick 2b87f42 ours &&     # clippy pass (conflicts with 6f5a844 in quirks.rs, work_mode.rs)
pick e4542b5 &&          # scene hints
pick 802c90d &&          # state.rs tests
pick ec1afeb ours        # clearer add-on text and messages; keep our config.yaml identity
```

- [x] **C. Auth, 2FA, security, effects**

```bash
pick ee0cfb4 - "wez/govee2mqtt#647" &&            # v2 login, 454 detection
pick f4351b8 ours &&                              # lockfile security bumps
pick d5f7e35 - "wez/govee2mqtt#647, wez/govee2mqtt#682" &&  # 2FA code
pick b0d3c71 &&                                   # clippy
pick 6049c16 - "wez/govee2mqtt#663, wez/govee2mqtt#662, wez/govee2mqtt#589"
```

- [x] **D. Scene correctness, request IDs, web UI**

```bash
pick b84d79d &&   # keep active scene during animation
pick 7d993f8 &&   # cache scene list
pick 48843cf &&   # scene icons and hints
pick b2c7737 &&   # real request UUIDs
pick e550412      # status badges, room grouping
```

- [x] **E. LAN resilience, IoT mode, music**

```bash
pick fbbbae4 &&   # LAN retry bound and circuit breaker
pick 5759ae0 - "wez/govee2mqtt#704" &&   # IoT work mode
pick 1962321 - "wez/govee2mqtt#704" &&   # work mode timestamp
pick 9e3d986 &&   # H60B0 is a floor lamp
pick d4819f1 - "wez/govee2mqtt#705" &&   # LAN music palette
pick 4f36df1 - "wez/govee2mqtt#705"
```

- [x] **F. Auth hardening**

```bash
pick 3c87648 - "wez/govee2mqtt#682" &&   # request the 2FA email
pick 0d459aa &&   # live 2FA harness (feature-gated)
pick 67f5ae0 &&   # withhold authenticated response bodies
pick 3c6c071      # lint
```

- [x] **G. Home Assistant entities**

```bash
pick 571e392 &&          # music sensitivity, palette option
pick e2b556e &&          # command-route parity
pick ec1a94a theirs "wez/govee2mqtt#369, wez/govee2mqtt#510, wez/govee2mqtt#667" &&  # fan platform
pick ca47245 &&          # H7124 nightlight, empty scenes
pick ad9756f &&          # only the async-trait bump survives the filter
git commit --amend -m "build: bump async-trait to 0.1.92" \
  -m "Cherry-picked-from: florianhorner/govee2mqtt-extended@ad9756f"
```
<!-- picks:end -->

### After the picks

- [x] Bring docs over and edit out `florianhorner` branding:
  `git checkout extended/main -- docs/CONFIG.md docs/LAN.md docs/MUSIC_MODE.md docs/SKUS.md docs/FAQ.md docs/LIVE_2FA_TEST.md`
- [x] Fix `LAN_HELP_URL` in `assets/components/devices.js`; it arrives pointing
  at `florianhorner/govee2mqtt-extended`.
- [x] Update `CLAUDE.md` for the new modules.
- [ ] Test 2FA against a real account (`docs/LIVE_2FA_TEST.md`).
- [ ] Smoke test on real hardware before releasing. `extended` states that
  several changes were not hardware tested.

### Deliberately not picked

| Commits | Reason |
|---|---|
| `6f2f5cc`, `2919b0e`, `edf2b54`, other `docs:` commits | Their fork's branding and docs |
| `46fe2c4`, `e15a58b`, `a83fb35`, `453edd7`, `6be08fe`, `71225fc`, `64942a0`, `b1cdd98` | Their version stamps and release tags |
| `c0a5985`, `3da8422` | Became empty in the trial (duplicate `261eb48` and `802c90d`) |
| `645ddca` | Already upstream |
| `da4aeb1`, `41cebe6`, `9b69eef`, `a97b0bd`, `cc56e8a` | Agent and workspace config |
| `6d4da34`, `715955a`, `37adfc4`, `5db31bb`, `08e7f7d`, `4d8cb4d`, rest of `ad9756f`, `f0d699d`, `e05c797`, `8df4bce`, `3f28296`, `f90e86b` | Their commit policy, proof logs, content guard, release notes |
| `bf75797`, `d1c23f7`, `3172c08`, `2dad7cf` | CI. Port by hand in Phase 4 |

**Cheaper alternative.** `git merge -X theirs extended/main` yields exactly the
`extended/main` tree in one step. You would then have to remove their branding,
policy workflows, proof logs, and release machinery by hand. Take it only if you
intend to track `extended` closely.

Their unmerged branch `feat/conditional-mqtt-route-guard` (2 commits, a test
that catches MQTT routes skipped at runtime) is worth a look later.

---

## Phase 2: upstream PRs

Apply one PR per commit, keeping the author:

```bash
N=739
git fetch upstream pull/$N/head
AUTHOR="$(git log -1 --format='%an <%ae>' FETCH_HEAD)"
git diff --binary "$(git merge-base upstream/main FETCH_HEAD)" FETCH_HEAD | git apply --3way --index
cargo check && cargo test && cargo clippy --all-targets &&
  git commit --author="$AUTHOR" -m "fix: <summary> (wez/govee2mqtt#$N)"
```

### 2a. Apply after Phase 1, in this order

All eight applied stacked on the Phase 1 result.

- [x] **#739** Tap-to-Run with the account token. Fixes #737 and #745; Govee has
  rejected the old token since early November 2026 and `extended` still uses it.
  **Highest priority.**
- [x] **#645** Accept localized (map) enum option names. Fixes #549, #565, #578:
  startup failure with H66A1 and similar. Needs `cargo fmt`. Its fallback
  stringifies unknown shapes; add a test with a fixture.
- [x] **#751** H605C quirk, enabling IoT control.
- [x] **#595** H61A9 LAN quirk. Closes #456.
- [x] **#687** Timeout around the MQTT connect. Fixes #686.
- [x] **#676** No follow-up poll after segment commands.
- [x] **#720** Re-publish availability every 60 s. Targets #572, #227, #110.
- [x] **#716** Per-model scene prefixes (H6022 and others). Targets #324, #666;
  check whether it helps #518. Its table is derived from a third-party reference,
  so only some models are likely to have been tested on hardware.

### 2b. Worth having; needs a manual port

- [x] **#703** Keep results when the cache write fails (#702: repeated logins
  led to a 24-hour account lockout). Conflicts in `cache.rs`, which `extended`
  rewrote. Port first.
- [x] **#730** Exit if MQTT does not reconnect within 5 minutes. `hass.rs`.
- [x] **#723** Recover when the IoT connection dies after a TLS EOF. `iot.rs`.
- [x] **#743** Prefer the Platform API color temperature range (#742, and
  possibly #731, #558, #372). `device.rs`.
- [x] **#711** Re-register only on HA `online`, debounced (#572). `hass.rs`.
  Review together with #720.
- [x] **#718** Show Offline in the Status sensor (partial fix for #551).
  `sensor.rs`.
- [x] **#648** Air quality monitor type, H5140 and H5106, CO2 sensor (#634,
  #561). Take only the device-type, quirk, and sensor parts. The PR also changes
  branding and panic handling.
- [x] **#697** Configurable HTTP listen address (#424, #200). The code applies;
  expect a docs conflict if the Phase 1 docs are in.

### 2c. Features

- [x] **#726** Light `transition` support (#684). The ramp was rewritten to be
  cancellable.
- [x] **#715** H1270 control over IoT.
- [x] **#734** Kettle sensors.
- [x] **#690** H6098 video mode (that commit only; its login change is
  superseded).
- [x] **#752** Local segment control, H6061 and H6066.
- [x] **#693** Cloud device events (#343).
- [x] **#717** H5086 energy monitoring (#416, #186).

Held back for the owner to decide:

- [x] **#736** Persist device identity across outages (#76). Not merged:
  replaced by a smaller change that saves Govee's last reply, so renames in the
  Govee app still reach Home Assistant. See #76 under 3a.
- [x] **#724** Scene effect speed. Taken in the fifty-eighth pre-release, with
  the unchecked indexing rewritten.
- [x] **#698** H1310 fan speed and toggles (#713). Taken in the eighty-fourth
  pre-release as skwash's smaller version (fork #82), tried on real fans.

### Do not merge: superseded

| PR | Superseded by |
|---|---|
| #650, #652, #656, #689 | Phase 1 auth (batches C and F) |
| #663, #664 | Phase 1 |
| #704 | Phase 1 (`5759ae0`, `1962321`) |
| #651 | Phase 1 (`802c90d`) |
| #263 | Phase 1 fan platform |
| #564 | #645. #564 changes the field type without updating its users, so it likely does not compile |
| #548 | #736 (refreshed version) |
| #640, #641, #679, #680, #681 | Dependabot action bumps; handled in Phase 4 |
| #688 | Dependabot cargo bump; regenerate after Phase 1 |

---

## Phase 3: unaddressed high-impact issues

Neither Phase 1 nor a clean Phase 2a PR resolves these. Each needs a test.

### 3a. Startup crashes and parsing

- [x] **#732** `pactType: -1` fails the whole device list. `DeviceSettings` and
  two sibling structs in `undoc_api.rs` use `Option<u32>`; use a signed or
  lenient type. Small, and fatal for affected users.
- [x] **#722** A 400 from the scene API removes all effects and snapshots.
  `get_scene_caps` uses `?` on both scene calls; degrade per source, as it
  already does for the undocumented source.
- [x] **#538** Malformed schema breaks discovery. A bad capability or device is
  now skipped. (The reported error matches the names bug fixed by #645.)
- [x] **#76** A cloud outage at startup exits the process. The account device
  list is now saved too, and used only when Govee cannot be reached; AWS IoT
  starts once a login succeeds. Untested against a real outage. The very first
  start still needs Govee.
- [x] **#536** An unopenable cache now falls back to memory instead of panicking.
- [x] Non-test `expect` audit. Only the in-memory cache fallback remains.

### 3b. 2FA and auth

- [ ] Confirm with a live account that Phase 1 resolves #682, #647, #627, #633.
- [ ] Find out what happens when the account token expires on a 2FA account.
  `refresh_token` is parsed but never used. **Unverified risk:** a later
  re-login could demand a new emailed code.
- [x] #702 (account lockout): covered by the #703 port and the #536 fallback.
  Not reproduced.
- [x] The add-on 2FA flow needed a restart within about 15 minutes. The code
  is now entered on the web page, with no restart. Run once against a real
  account on 2026-12-07 (standalone, port 8057); not yet through Home Assistant
  ingress.

### 3c. LAN

- [ ] **#707** "timed out waiting for status". Gather logs; check whether the
  Phase 1 retry changes affect it.
- [x] **#742** H60C1 goes dark on color temperature. Covered if #743 is ported.
- [ ] **#667** Purifier PM2.5 and AQI missing. Phase 1 adds air-quality sensor
  handling; retest, since PM2.5 may still be absent.
- [ ] **#735**, **#729** Scenes accepted but not applied. Retest after #716.
- [ ] **#623**, **#542** Slow cloud control and 429s. The H6006, H600D, and
  H601B quirks below should reduce Platform API use.

### 3d. MQTT and state stability

- [ ] **#749** 100% CPU spin in the libmosquitto thread after a broker restart.
  No PR. Likely in `mosquitto-rs`; reproduce first. #730 does not cover it.
- [x] IoT subscriber failure: the #723 port restarts it with backoff. Whether
  that helps **#696** is unknown.
- [ ] **#631**, **#486**, **#408**, **#142**, **#402** "Please specify the mqtt
  broker" or broker unavailable at boot. `run.sh` now waits for the broker;
  check whether blank-config startup still fails.
- [ ] **#508** State does not update after a command.
- [x] **#551**, **#509**, **#563**, **#465** Offline devices still look on.
  Opt-in `offline_unavailable` setting.
- [x] **#719**, **#712** Toggles now show the state last commanded.
- [x] The MQTT client ID no longer contains `/` (#659, #661).

### 3e. Small quirk and option wins

- [x] **#621** IoT quirks for H6006, H600D, H601B
- [x] **#605** H6039 LAN quirk (LAN support rests on one reporter)
- [x] **#577** H616D quirk (from the report; no device metadata)
- [ ] **#731**, **#558**, **#591**, **#567** Wrong color temperature ranges.
  #743 covers devices whose Platform API reports a range. LAN-only lights can
  still show 9009 K, from integer mired rounding.
- [x] **#116** Discovery prefix add-on option

---

## Phase 4: CI/CD, Docker, and rebrand (done, unpublished)

Add-on `govee2mqtt_revived`, image `ghcr.io/fleshinachair/govee2mqtt-revived`.
Publishing steps are at the top of this file.

Left for later:

- Dependabot action and cargo bumps.
- Run the Python test for the 2FA harness in CI.
- `scripts/cliff.toml` still links `#N` to `wez`, which is right for upstream
  numbers and wrong for this fork's own.

---

## Do not spend time on these

Nothing here was closed or commented on upstream. This is local triage.

### Fixed upstream already (in release 2026.03.25 or later)

- #607, #609: UTF-8 panic on non-ASCII preset names
- #603: reported as the same panic (likely; the thread also shows a cache error)
- #323: byte-slicing panic of the same class (**unverified**, 2024 report)

### Expected fixed by Phase 1: verify, then ignore

- #617, #618: panics and exit code
- #647, #682, #627, #633: 2FA / status 454
- #626, #637, #649: "app version is too low" (one #626 commenter says release
  2026.03.25 already fixed it)
- #589, #748: empty `supported_color_modes`
- #510, #555: sensor values wrapped in `{"value": ...}`
- #369: value format only; the air quality index mapping is still unconfirmed
- #705: music palette notes (implemented)
- #87, #237, #242, #262, #438, #620: fan entities (likely; no hardware check)

### Duplicates: work the primary only

| Duplicate | Primary |
|---|---|
| #745 | #737 |
| #565, #578 | #549 |
| #637, #649 | #626 |
| #647, #627, #633 | #682 |
| #609 | #607 |
| #227, #572 | #110 (likely one cause) |
| #408, #486, #631 | #142 (likely one cause) |
| #661 | #659 |
| #692 | #192 |
| #750 | #747 |
| #416 | #186 |

### Won't fix: Govee, firmware, or environment

- Labelled `responsible:govee`: #35, #40, #49, #79, #96, #112, #178, #239, #245,
  #249, #316, #346
- Maintainer attributes it to Govee's API or the device: #53, #62, #153, #202
- Firmware (Govee rolling out an update): #747, #750
- User network setup, see `docs/LAN.md`: #175, #251, #360
- User's broker: #593
- Fixed outside this project (Mosquitto add-on 7.0.1): #659, #661
- Platform dropped by Home Assistant (armv7): #517

### Out of scope: needs BLE or major reverse engineering

- #99 (umbrella), #61, #118, #220, #296, #560, #569, #630

### Meta, not actionable

- #557 (compliment), #700 and #746 (maintenance status; see Phase 4)

### Stale: skip unless someone reproduces on a current build

A heuristic by age, not a judgement that these are invalid. The list is every
issue with **no update since before 2025** that is not named elsewhere in this
file.

#65, #67, #83, #84, #100, #102, #107, #109, #114, #119, #128, #130, #134, #136,
#139, #140, #145, #149, #154, #155, #157, #165, #166, #169, #171, #185, #191,
#193, #201, #203, #205, #207, #210, #221, #231, #258, #259, #260, #264, #276,
#281, #282, #284, #285, #286, #288, #290, #293, #298, #300, #301, #303, #304,
#307, #311, #312, #317, #318, #320, #325, #327, #329, #330, #335, #338

**Not covered by this plan:** 136 of the 324 open issues are not named anywhere
in this file. 65 of them were last updated between 2025-01-01 and 2025-11-25,
and 71 since. Absence here says nothing about their importance.
