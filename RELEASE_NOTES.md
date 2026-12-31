# Govee to MQTT (Revived): ninety-ninth pre-release

Based on [wez/govee2mqtt](https://github.com/wez/govee2mqtt) `2026.03.25-ab9deb66`.

**This is a build for testers.** It passes its automated tests, but very little
has been tried for real: earlier pre-releases ran on one setup with three lights
on the LAN, and one contributor has since signed in to a real Govee account with
two-step verification. Reported back on recent builds: effects work on an H607C
over the LAN; on/off and the effect picker on the web page work with an H6062;
the web page matches the Home Assistant theme; Rhythm and Stippling
palettes work on an H60B2; **Unavailable When Offline** marked offline H601C
lights unavailable (the way back is untested); moving from wez's add-on kept all
121 entities on one setup (on the tenth pre-release); on a Raspberry Pi it
runs and every Tap-to-Run shortcut works, with a real Govee account; on an
H6104, brightness reads back correctly, whether set from Home Assistant, the
Govee app or Alexa; the H1250's main light and ring switch separately; segment
colour and `set-pixels` work over the LAN on an H706C;
**Unavailable When LAN Stops Answering** marked an H706B unavailable and
brought it back; a lamp added while the bridge was running gained its name
and effects without a restart; an H6602 sync box shows the scene picked in the
Govee app and the right brightness, and stays off once switched off; an H6076 whose
power was cut went to Missing in Home Assistant after 15 minutes, and back to
Available with the power; the two bars of an H6046 switch one by one; and an H1310
ceiling fan that was stopped starts at the speed picked in Home Assistant.
Take a Home Assistant backup first. Moving from wez's add-on: see
[the migration steps](README.md#migrating-from-wezgovee2mqtt-zero-entity-loss).
What to try, and how to report it: [TESTING.md](TESTING.md).

**Needs Home Assistant 2025.2 or newer.**

**Turn on the add-on's Watchdog switch.** The bridge now exits on purpose when it
cannot recover by itself, and relies on being restarted.

References such as `wez#739` are issues and pull requests in
[wez/govee2mqtt](https://github.com/wez/govee2mqtt).

## New since the ninety-eighth pre-release

* **Ceiling fans H1310 and H1370: the fan speeds are no longer among the light's
  effects.** Set them with the fan entity or the Fan Speed select. An automation that
  picks "Speed 3" as an effect of the light keeps working, and the light keeps the
  scene it was showing. The bridge's own web page listed the speeds with the scenes, so
  the speed can no longer be set there. By MatrixJson (#96), who tried it on an H1310.
* **Every way of setting a fan speed now starts a fan that is stopped**, and Home
  Assistant shows it as on without a Govee account too. Not tried on a real fan.

## New since the ninety-seventh pre-release

* **Ceiling fans H1310 and H1370: a fan entity** with on/off, speed and direction, so
  that fan cards, voice control and automations can use them as fans. Setting a speed
  starts a fan that is stopped, and speed 0 stops the fan without touching the light.
  It needs a Govee API key; to follow the remote and the Govee app it needs your Govee
  account as well. The light, the switches and the Fan Speed select stay as they are.
  By MatrixJson (#95), who tried it on an H1310. Not tried on an H1370.

## New since the ninety-sixth pre-release

* **The log times a light that comes back on after "off".** The bridge sends "off"
  again to a light that still says it is on. For such a light with LAN control, the log
  now says when it went off, whether it came back on within seconds, and how long after
  the last "off" that was. The bridge asks it six more times over 20 seconds for this;
  a light that goes off the first time is not asked more often. **Report a problem**
  counts these as `came_back_on`. This only watches: nothing changes in how lights are
  switched. For #87.

## New since the ninety-fifth pre-release

* **A light that ignores "off" over the LAN is switched off through Govee's cloud.**
  Some lights answer over the LAN and do nothing they are told there. One that still
  says it is on after three times "off" now gets it once more, through your Govee
  account or API key. That takes about 5 seconds. "On" is never repeated this way, and
  nothing changes for a light that does as it is told. From Cweatherington's log of an
  H70A1 (#87); not tried on a real light yet.
* **The web page shows what is on.** The tile beside a name is filled when the device
  is on and an outline when it is off, for plugs too. It changes as soon as you tap it,
  and so do the words. What cannot be switched has only an icon. Suggested by jknysz
  (#93).
* **Color on the web page follows the white.** With the light on white, it went on
  showing an earlier colour. Found by jknysz (#94).
* A device that went silent reads `Last seen: On` on the web page, and its icon is
  dimmed (#57). A Bluetooth-only device of an unknown model has a Bluetooth icon
  instead of a light bulb (#93). Both suggested by jknysz.

## New since the ninety-fourth pre-release

* **The web page works on a phone.** On phones and tablets your devices are now a
  list: the tile switches a light, and a tap on its name opens its brightness, white,
  colour, effect and details. A computer keeps the table. Proposed by jknysz (#93).
* **Scrolling past a slider no longer changes a light.** On a touchscreen, a swipe
  that began on a slider scrolled the page and also sent the new value to the light.
  Reported by jknysz (#92).
* **The web page says `Missing` too.** A light without power went on showing a green
  **Local network** there, while its Status sensor in Home Assistant read Missing.
  Found by jknysz, who also cut the power to a real H6076 to check that sensor (#57).
* **H6076: scenes go over the LAN first.** Through Govee's cloud the lamp accepted
  them and did nothing. Needs LAN control; without it, nothing changes. `Music:`
  effects still go through the cloud. Tried by jknysz on their lamp (#91).
* **H6046: a switch for each bar**, Left Bar and Right Bar. Needs your Govee email and
  password. Written by brianegge, who tried it on their own lamp (#90).
* **H61A2: segments work over the LAN**, and without an API key. Written by brianegge,
  who measured each segment on a 5 m rope (#89). The bridge itself has not been tried
  with it yet.
* Device IDs on the web page are shortened to their end. Click or tap one to see all
  of it.

## New since the ninety-third pre-release

* **The log says when something else switched a light.** Two owners have lights that
  come on, or stay on, by themselves (#87, #88), and Home Assistant does not show why.
  Now you find a line such as `Wall glide was switched on, but not by this bridge`,
  and **Report a problem** counts them. The
  [FAQ](docs/FAQ.md#a-light-turns-on-or-off-by-itself-what-did-it) says where to look
  next.
* **A light switched off during a fade stays off.** If you switched a light off by hand
  or in the Govee app while Home Assistant was fading it, the next step of the fade
  could switch it on again. This was ours, since fades were added in November, and
  only for lights with LAN control.
* **Checked: the bridge does not switch lights on by itself.** A new test goes through
  every Wi-Fi model in our table, and fails if the bridge sends one anything but a
  question while nobody is using it.

## New since the ninety-second pre-release

* **A scene started on a light that is off keeps its name.** Govee's API key service
  can go on saying "off" for several seconds after the light has come on. The bridge
  took that as the end of the scene, so Home Assistant showed no effect while it was
  playing. Now such a late "off" no longer counts in the first 25 seconds, unless the
  light has been switched off since. This affected lights that the bridge reads with
  your API key. Found by brianegge on an H6602 (#85); not tried on a real light yet.

## New since the ninety-first pre-release

* **H6602 sync box: a scene picked in the Govee app shows up in Home Assistant**,
  within about a minute. Written by brianegge, who tried it on their own box (#85).
  Needs your Govee email and password. It does not use your API key's request limit,
  and no other model is asked.
* **H6602 and H7145: what only the API key service reports stays up to date.** Both
  are asked for a report every minute, the H7145 for its Tank Empty sensor since the
  seventy-third pre-release. That kept the bridge from reading the API key service
  every 15 minutes, as it does for other devices.
* **One scene list that fails no longer costs a light all of its effects.** Govee
  keeps DIY scenes on a list of their own. If either list could not be read, the
  light could be left without effects. Now you get those of the other list.
* **A light that is on no longer shows as off** when Govee's reply leaves out whether
  it is on.

The last two were found in
[govee2mqtt-extended](https://github.com/florianhorner/govee2mqtt-extended). Nobody
has reported them here, and only the scene of the H6602 has been tried on a real
device.

## New since the ninetieth pre-release

* **A new setting for lights that do not react at times: Repeat Missed Commands**
  (`repeat_missed_commands`). It is for lights without LAN control, which get their
  commands through your Govee account, where some get lost. A command that such a
  light does not answer is sent once more. A light that misses three in a row is
  controlled with your API key for a day.
  * **It is off, and nothing changes until you turn it on.** Nobody has tried it on
    a real light yet.
  * "On" is never sent twice, so that a light somebody has just switched off by hand
    does not come back on.
  * Lights with LAN control do not need it: what they miss is always sent again.
* **The log suggests that setting** for a light that often misses commands, once for
  each light.
* **Finding the right setting is easier.** The
  [configuration page](https://github.com/fleshinachair/govee2mqtt-revived/blob/main/docs/CONFIG.md#which-setting-do-i-need)
  now starts with a list of problems and the setting for each.
* **Report a problem** shows how often each light answered a command, which tells us
  which models this can be relied on for.

The idea comes from
[homebridge-govee](https://github.com/homebridge-plugins/homebridge-govee) and
[lasswellt/govee-homeassistant](https://github.com/lasswellt/govee-homeassistant).

## New since the eighty-ninth pre-release

Four fixes for things that owners and developers worked out in two other projects,
[govee2mqtt-extended](https://github.com/florianhorner/govee2mqtt-extended) and
[lasswellt/govee-homeassistant](https://github.com/lasswellt/govee-homeassistant).
Thank you to both.

* **The bridge finds an MQTT broker that starts after it**, for instance after a
  power cut. The connection could get stuck after a first failed attempt, and then
  it took up to an hour before the bridge gave up and was restarted (perhaps
  wez#402). Found by cchip201 for govee2mqtt-extended.
* **A colour, white or brightness that a light missed on the LAN is sent once
  more.** Until now only on and off were repeated. This is for every light with LAN
  control. A light that says it is off is left alone.
* **Ceiling light H60A6: it stays off again with firmware 1.00.48** (wez#747). That
  firmware restarts the light when it is switched over the LAN, and 20 seconds
  later it is back on. For firmware 1.00.42 to 1.00.48, on and off now go through
  your Govee account or API key. Everything else stays on the LAN. Govee's own fix
  is firmware 1.00.49, which is switched over the LAN as before.
* **String lights with more than 16 bulbs: the far ones can be set one by one.**
  The last release did this for the H7026. Now it also covers the H7038, where an
  owner has reached all 30 bulbs this way, and other lights for which Govee lists
  17 to 32 segments, such as the H702B (wez#473) and perhaps the H705D (wez#701).
  **Nobody has tried it on those yet.** Needs your Govee email and password; without
  them those lights work as before. The far bulbs have no brightness of their own,
  so the bridge darkens their colour.

**None of this has been tried on a real device with this bridge yet.**

## New since the eighty-eighth pre-release

Five models gain something that owners worked out in two other projects,
[lasswellt/govee-homeassistant](https://github.com/lasswellt/govee-homeassistant)
and [Kosztyk/govee_native](https://github.com/Kosztyk/govee_native). Thank you to
both, and to the owners who tested there. Each fix is limited to the models named.

* **H7105 and H7107 tower fans: oscillation works.** Govee's API key service says
  "success", but the fan does nothing, and one owner's fan even dropped off the
  Wi-Fi (wez#709). The command now goes through your Govee account, the way the
  Govee app sends it. It keeps the swing angle that you set in the app, and the
  switch follows the app and the remote. An owner confirmed these commands on an
  H7107. **Needs your Govee email and password.**
* **H7026 string lights: bulbs 17 to 30 can be set one by one.** Until now a colour
  for one of them coloured the whole string (wez#733). An owner set bulbs 2, 15, 17
  and 30 this way. These bulbs have no brightness of their own yet, so the bridge
  darkens their colour instead. Needs your Govee email and password, or the light on
  the LAN.
* **H6022 and H612F: music effects.** With Govee's API key service the H6022 went
  dark in music mode (wez#442), and the H612F did nothing. An H6022 owner confirmed
  that the new way keeps the lamp lit. **Nobody has tried it on an H612F yet.** On
  the H6022, tell us if Spectrum and Rolling are swapped: the sources disagree.
  Needs your Govee email and password, or the light on the LAN.
* **H7076 wall light: 4 segments instead of 15.** An owner tried them all, and the
  other 11 do nothing. Their entities go away. If yours has more that work, set
  [`segment_counts`](docs/CONFIG.md) and tell us.
* **H7124 air purifier: a switch for the display light.** Tested on two units in
  Govee Native. **Needs your Govee email and password.**

**None of this has been tried on a real device with this bridge yet.** All other
models work as before.

## New since the eighty-seventh pre-release

* **Docker: the standalone image has a health check.** `docker ps` now shows
  whether the bridge works, without any setup. It turns `unhealthy` when the bridge
  does not answer or has lost the MQTT broker. The check is a new command,
  `govee health`, and `/api/health` tells other monitors the same. Asked for by
  magdalar (#84). See [the health check](docs/DOCKER.md#health-check). **If you set
  the web page's port with `--http-port`** instead of `HTTP_PORT`, the check has to
  be told as well, or it shows `unhealthy` although all is well. The add-on does
  not change.
* **H60A1: the two experimental switches are gone.** konigjanos tried **Main Panel**
  and **Ring**, and they did nothing. They also found the Govee app saying that a
  colour lights the panel and the ring, and a white temperature the panel alone. A
  warm white picked as a colour lights both (#51). See
  [the FAQ](docs/FAQ.md#the-panel-and-the-ring-of-the-h60a1).
* **Dropping one stored answer from Govee no longer loses another that is just being
  saved.** Until now that cost an extra request, for example for a scene list.

The health check works in magdalar's own setup (#84).

## New since the eighty-sixth pre-release

* **Extra switches no longer flip back.** This goes for oscillation, a gradient, a
  ring light and any other switch besides the main power. A late report from Govee
  used to turn such a switch back in Home Assistant, sometimes until the next one a
  quarter of an hour later. Now it shows what you asked for until the device
  confirms it. If the device does not follow, the switch goes back after about half
  a minute, which used to be at once.
* **New setting, off by default: Show Unknown States** (`show_unknown`). Lights,
  power switches and humidifiers show as "off" when nothing has said whether they
  are on. With this they show as unknown, with separate on and off buttons.
  **Check your automations before you turn it on:** one that waits for "off" does
  not react to "unknown". See
  [the settings](docs/CONFIG.md#unknown-states).

Unless you turn that on, the main power, brightness and colour work as before.
**Neither has been tried on a real device yet.**

## New since the eighty-fifth pre-release

* **H60A1: experimental switches for the panel and the ring.** Govee's API key
  service cannot light both at once, and konigjanos found that all 13 segments are
  slices of the ring (#51). (Taken out again in the eighty-eighth: they did
  nothing.) The bridge now offers **Main Panel (experimental)** and
  **Ring (experimental)**, which send what works on the H1250 and H1270. **Nobody has
  tried this on an H60A1 yet.** They need your Govee account signed in, and start
  disabled: enable them on the lamp's page in Home Assistant. See
  [the FAQ](docs/FAQ.md#the-panel-and-the-ring-of-the-h60a1).

Nothing changes for any other model.

## New since the eighty-fourth pre-release

After about 130 fixes, we looked for causes that keep coming back, to protect
lights that nobody has reported yet.

* **Brightness above 100% is corrected on any light.** Some lights count
  brightness up to 254, so 70% showed as 179%. That was fixed for three models,
  one at a time. Now any light that reports clearly more than 100 is converted
  from then on, also after a restart. A dim light can be a few percent out. Only
  what Home Assistant shows changes, not what is sent to the light. If a light
  now shows too low a brightness, press **Purge Caches**, restart, and tell us.
* **The bridge notices when a light ignores a command.** Govee often answers
  "success" although nothing happened. The bridge now compares each on, off and
  brightness command with what the light reports afterwards. It writes a line in
  the log when they differ, and **Report a problem** lists the counts for each
  light. Nothing is sent again. A light that someone else changed right after the
  command counts too, so look at the pattern, not at a single one.
* **One entity can no longer hold up the others.** When one could not work out its
  state, the update stopped there. The rest of that device kept their old state,
  and at startup so did every device after it. A humidifier without an API key
  could cause this.
* **Mode/Scene goes empty when a scene has ended.** On purifiers, humidifiers and
  other devices that are not lights, it kept showing the last one, as Home
  Assistant ignores the empty value that we sent. It now gets `None`, which also
  goes for anything of yours that reads the MQTT topic `notify-mode-scene`.
* **How to contribute, and the rules we follow,** are now in
  [CONTRIBUTING.md](CONTRIBUTING.md).

We found all of this by reading the code and the list of fixes. **None of it has
been tried on a real device yet.** Lights that already work should behave as
before.

## New since the eighty-third pre-release

* **H1310 ceiling fan: the switches show their real state, and there is a Fan
  Speed select.** The fan, its direction and both lights now follow the remote
  and the Govee app. This needs your Govee account signed in, as Govee's API key
  service does not say what they are doing. The speeds also stay in the light's
  effect list, so automations that use them keep working. By skwash, who tried it
  on their H1310s (#82), with the select adapted from Kuro4S (wez#698). An H1370
  gets the same, but nobody has tried one.
* **H7129 air purifier: PM2.5, and a nightlight that shows and switches
  correctly.** Mode and speed follow the unit and the Govee app. Off now switches
  the nightlight off instead of setting its brightness to 0, and On no longer
  sets it to 100%. By skwash, who tried it on their H7129 (#83).
* **The log says why Govee refused a command**, when Govee gives a reason in
  plain words. The rest of the reply is still left out, as it may hold private
  details.

After skwash's tests we made four small changes, not yet tried on a device: a
report about the fan alone no longer shows its light as on, the H1310's light
keeps its icon, an H1370's commands go the way they did before, and the
purifier's mode is read from the API key service again if its own reports stop.

The eighty-third pre-release is confirmed on an H60A1: all 13 segments change
together in about a second, down from 15 (konigjanos, #51). On an H6117,
brightness now reads back correctly (KBarney99, #79). That strip still misses
some commands that Govee accepts, which is not solved.

## New since the eighty-second pre-release

* **Segments set together now change together.** The bridge has meant to put
  them into one request since 17 December, but it finished each segment before
  it looked at the next, so it never did: the 13 segments of an H60A1 took 26
  requests and 15 seconds. One colour and brightness for all of them should now
  take two requests. This goes for every light whose segments go through Govee's
  cloud, and for the H6079. Each further colour takes one more request. Found by
  konigjanos (#51).
* **H6054: the brightness slider should work again.** Our change of 23 December
  was wrong: it assumed that every H6054 counts brightness from 20 to 254, as
  one owner measured. Others count from 0 to 100, and stopped reacting.
  Brightness goes through Govee's cloud API again, as it did before 14 December,
  if you have an API key. If you saved scenes since 14 December, check their
  brightness and save them again. Reported by pcmike (#73).
* **H6117: brightness reads back correctly.** Some of these strips count from 6
  to 254, so 70% showed as 179%. Reported by KBarney99 (#79).

For the H6054 and the H6117, the bridge shows the reported number as a
percentage until that light has once reported more than 100. From then on it
converts it, also after a restart.

**None of this has been tried on a lamp yet.** iskiselev has confirmed that the
eighty-second pre-release works well on their H6079 (#70).

## New since the eighty-first pre-release

* **H6079 Floor Lamp Pro: its segments react at once.** If the lamp has LAN
  Control on, segment colours, brightness and Off now go over the LAN instead of
  through Govee's cloud, with nothing to set. iskiselev found that the lamp takes
  them that way (#70). The cloud is still used while the lamp, or its base or
  pillar, is off, and once more for a command that the lamp's own report shows it
  missed, which needs the Govee account sign-in.
* **H6079: no more flicker, and On works.** With segments over the LAN, Home
  Assistant went back to the old colour for about five seconds, and On did
  nothing for a dark segment. The new colour now shows at once, and On lights a
  dark segment white.

The lamp's reports show two segments of its pillar changing over the LAN.
Dimming, the base, and these two fixes **have not been tried on a lamp yet.**
Only the H6079 changes. If you had set `lan_segments` for it, you can clear that.

## New since the eightieth pre-release

* **H619A and H619C strips no longer flash when switched on dim.** Setting only
  a brightness, or starting a fade, on a strip that is off lit it at its previous
  brightness for about a quarter of a second. The brightness now goes first, as
  it already did for a scene. Over the LAN only. The H61C3 keeps the old order
  for these two, as nobody has tried it there. Found by mnbf9rca on their H619C
  (#75); **the new order has not been tried on a strip for these two cases.**

mnbf9rca has also confirmed that borrowed scenes play on their H619A and H619C,
and that Next Scene steps through them (#74).

## New since the seventy-ninth pre-release

* **Security updates to the libraries inside.** Nine libraries, among them those
  for encrypted connections, move to versions without known vulnerabilities
  (#76).
* **The cache file is read by a maintained library.** The saved sign-in, device
  lists and scenes were stored through a library that held the bridge on an old
  SQLite with a known vulnerability. The file and its contents stay as they are,
  so your sign-in should carry over. That is tested automatically, but **has not
  been tried with a real Govee sign-in:** if you are asked to sign in again
  after this update, tell us (#77).
* **Pull requests are checked for vulnerable libraries** (#78).

All three from mnbf9rca.

iskiselev has since confirmed on their H6079 that a segment that misses a command
gets it again: all 14 now end up off (#70).

## New since the seventy-eighth pre-release

* **H619A and H619C strips no longer show as off while an effect plays.** They
  take a brightness, colour or effect without counting as switched on, so the
  bridge now switches them on as well, as it already did for the H61C3.
* **A dim scene no longer starts with a bright flash on these strips.** When a
  scene and a brightness are sent together over the LAN to an H619A, H619C or
  H61C3 that is off, the brightness now goes first, then the power, then the
  scene. **Not tried on an H61C3:** if yours now takes about five seconds longer
  to start a scene from off, tell us.

Both from mnbf9rca, who tried them on an H619A and an H619C (#75).

## New since the seventy-seventh pre-release

* **Borrow scenes from another model.** A new setting, empty by default
  (`extra_scene_models`, `GOVEE_EXTRA_SCENE_MODELS`). List a model there, such
  as `H608B`, and your other lights on the LAN also get its scenes, with the
  model in the name: `Bonfire (H608B)`. A borrowed scene always goes over the
  LAN, and may look different on your light or do nothing. With the setting
  empty, nothing changes. From mnbf9rca, who tried two scenes of the H608B on
  H619A and H619C strips (#74). See
  [Scenes from other models](docs/CONFIG.md#scenes-from-other-models).

Wueschli has since confirmed that Ocean starts the ripple light of their H60B0
(#72).

## New since the seventy-sixth pre-release

* **H6079 Floor Lamp Pro: a segment that misses a command gets it once more.**
  When all 14 segments were switched off one after another, Govee's service
  answered "success" each time, but three stayed on. The lamp's own report shows
  which ones, so the bridge now sends those once more. It does so only if the
  segment still shows what it did before the command, and not if the lamp has
  since been given another command, plays a scene, or is off. This needs the
  account sign-in, as the report comes that way. **Not tried on the lamp.**
  Found from the log of iskiselev (#70).
* **H6079: brightness set on several segments at once goes in one request,** and
  the slider of a segment no longer jumps back for a few seconds until the lamp
  has reported.

## New since the seventy-fifth pre-release

* **H6054: brightness no longer stops at 35%.** Since the pre-release that made
  its colours work (14 December), brightness went to the H6054 as 0 to 100 over
  Govee's account connection, where the lamp counts from 20 to 254. Setting 100%
  read back as 35%, and a scene saved from that got darker each time it was
  applied. It is now sent on the lamp's own scale. **Not tried on an H6054**, so
  tell us if it is too bright or too dim. Found by pcmike (#73).
* **H60B0: scenes over the LAN start the ripple light.** After a white scene, a
  scene such as Ocean lit the ripple light but left it standing still, unlike
  the Govee app. Scenes are now packed the way that sets it moving. From
  Wueschli, who tried the packets by hand on their lamp (#72). The same packing
  is used for a model we have no rule for, if its scenes are wrapped in the same
  way; that has not been tried.
* **H6079 Floor Lamp Pro: segments follow the base and the pillar.** Segments 1
  to 9 are the pillar and 10 to 14 the base. With only one of the two on, the
  segments of the other now show as off. Turning a segment on while the lamp is
  off now turns the lamp on, and turning one on while only its part is off turns
  that part on; before, nothing happened. From iskiselev (#70).

## New since the seventy-fourth pre-release

* **H6079 Floor Lamp Pro: three fixes to its segments.** iskiselev tried the
  last pre-release (#70): Off and On on a segment work, and:
  * A segment that was switched off showed as on again for a few seconds,
    until the lamp's own report arrived. The bridge now remembers what it has
    just set.
  * The lamp has 14 segments, but Govee's service says 16, so two lights that
    did nothing were added and always showed as off. The H6079 now has 14. The
    two lights already in Home Assistant become unavailable and can be deleted.
  * With the lamp switched off, its segments showed as on. They now show as
    off. Changing a segment's colour still switches the lamp on, which is how
    Govee's service behaves.

## New since the seventy-third pre-release

* **H6079 Floor Lamp Pro: its segments follow the lamp.** The lamp reports the
  colour of each of its 14 segments in its status report, and the bridge now
  reads it, so a segment changed in the Govee app shows in its Home Assistant
  light. **Off** on a segment now sends black, which is how the Govee app
  switches a segment off, and **On** on a segment that is black sets it to
  white. Only the H6079 changes. Reading the segments follows the lamp's own
  report; black through Govee's cloud service has not been tried on the lamp,
  so tell us if Off does nothing. Found from the logs of iskiselev (#70).

## New since the seventy-second pre-release

* **H7145 humidifier: a Tank Empty sensor.** Govee's service does not pass on
  the humidifier's water report, so there was no way to see that a tank had
  been refilled, and the Out of Water event could be missed. The humidifier
  itself says whether its tank is empty in a status report; the bridge now
  asks it once a minute over the account's cloud connection and shows a Tank
  Empty sensor that turns on when the tank is empty and off once it holds
  water again, also while the humidifier is off. It needs the account sign-in,
  and only the H7145 is asked. The packet is the one the kettles use. From
  evilpig, who read it on their own humidifier and sent the packets (#69).
  Untried by us on a humidifier.
* **FAQ: the H60A1 on a network without internet.** The reporter's lamps
  went on working on the blocked network after a couple of hours online (#68).

## New since the seventy-first pre-release

* **H6079 Floor Lamp Pro: the base and pillar switches show their state.**
  Govee's service does not say whether either light is on, so the two switches
  stayed unknown. The lamp does tell Govee's cloud in its status report, and
  the bridge now reads the base and the pillar light from it, so the switches
  follow the lamp, including a change made in the Govee app. Only the H6079 is
  read this way. Found from the logs of iskiselev (#65).
* **FAQ: lamps on a network without internet.** One report of three H60A1
  lamps that left their Wi-Fi when the network was blocked from the internet,
  and stayed once port 80 was allowed out. Nothing changes in the bridge
  (#68).

## New since the seventieth pre-release

* **H16B0: the bar's segments are numbered from the top.** Segment 1 was the
  bottom of the bar while Vibrant Color 1 is its top, so the 17 segment lights
  now run down the lamp: the bar from its top (1 to 8), then the upper ring,
  then the lower ring. The rings are unchanged. The segment lights are
  experimental and disabled at first; the eight on the bar are renamed, so
  enable them again if you had. From kaisengit (#66).
* **A guide to finding what a lamp understands.** `docs/PROBING.md`, with two
  small Python scripts in `scripts/` that send one candidate packet at a time
  to a lamp on the LAN and ask what it did. It is how the H16B0 and the
  separate lights of the H60B0 were worked out, so that the same can be done
  for other models. Nothing in the bridge changes. From kaisengit (#67).

kaisengit has since tried the H60B0 Ripple Flow Rate, the H16B0 segment lights
and the Vibrant effect of the previous pre-release on their lamps, and reports
that all three work.

## New since the sixty-ninth pre-release

* **Keep scenes off the cloud: LAN Scenes Only.** A new setting, off by
  default (`lan_scenes_only`, `GOVEE_LAN_SCENES_ONLY`). With it on, a scene of
  Govee's library goes to a light that answers on the LAN over the LAN, and if
  sending fails the command fails: it is not tried again through the cloud,
  where a late copy can overwrite a newer scene. It includes Prefer LAN Scenes.
  DIY scenes, snapshots, Music effects, a name that is not in the library and a
  light that is not found on the LAN still use the cloud. The scene library
  gets 15 seconds instead of 3 before the LAN is given up on. From smint86
  (#60).
* **Sunrise over the LAN.** With Prefer LAN Scenes or LAN Scenes Only on, the
  built-in effects whose scene code is 0 (Sunrise on an H6871) are sent over
  the LAN too, as they were skipped before. smint86 reports Sunrise plays
  correctly that way on an H6871 (#60).
* **A message when a scene has been applied.** After a scene is set, the
  bridge publishes `{"scene": "<name>", "via": "lan"}` or `"via": "platform"`
  on `gv2mqtt/<id>/scene-applied`, not retained. `platform` follows Govee
  accepting the request; `lan` follows the light answering a status query sent
  after the scene packet, and a light that does not answer gets no event. For
  automations that wait for a scene to arrive. From smint86 (#59).
* **A device that drops the IoT connection is left alone.** Two cloud-only
  bulbs that Govee's account still lists, but that the account can no longer
  write to, made AWS IoT close the connection every time they were asked for
  their status, and the replies to the other devices asked at that moment were
  lost, so lit bulbs showed as off for 15 minutes. A drop is now put down to
  the devices asked in the three seconds before it: one alone is not asked over
  IoT for six hours, and several are asked again at the next pass, one at a
  time. The log names the device, and the FAQ says that `ignore_devices` ends
  the question. Found by peas (#61).
* **H60B0: Ripple Flow Rate.** A number, 0 to 100%, for how fast the Ripple
  Light moves, over the LAN. The lamp does not report it, so Home Assistant
  shows what was last set. From kaisengit (#62).
* **H16B0: the 17 segments as part lights.** Experimental, disabled at first,
  next to the Bar and the two rings that they make up. From kaisengit (#63).
* **H16B0: the Vibrant effect.** Experimental. An entry in the effect list
  paints the lamp with a blend of up to five colours, held by five lights,
  Vibrant Color 1 to 5; the colours go back to the defaults when the bridge
  restarts. From kaisengit (#64).

**Not yet tried with this code:** the three H16B0 and H60B0 additions have run
only on kaisengit's own branch, and kaisengit is away from the lamps for a few
weeks. The scene event and Sunrise over the LAN have run only in smint86's
build, on an H6871. The IoT fix has not met the two bulbs that showed the
problem.

## New since the sixty-eighth pre-release

* **A silent device's Status now reaches Missing.** A light that stops
  answering, such as one whose power is cut at the wall, changed nothing for
  the Status sensor to report, so Home Assistant kept showing its last Status,
  Available, for as long as it stayed silent. The bridge now republishes the
  device once, when its last reading is a poll and half a minute overdue (a
  little over 15 minutes), so that its Status reads Missing. The light's own
  on or off is not changed: Unavailable When LAN Stops Answering is still the
  setting that marks a light unavailable. After a restart with the light still
  unpowered nothing has seen it answer, so this does not cover that case.
  Found and reported by crameyg (#57).

**Not yet tried with this code** on a light whose power is cut.

## New since the sixty-seventh pre-release

* **A Screen Sync select for the H6099 (a test).** The H6099 TV backlight gets
  a select, **Screen Sync (experimental)**, with four choices: Movie or Game,
  each with Part (each side follows its own edge of the picture) or All (one
  colour from the whole picture). Game follows the screen quickly and Movie
  slowly. It is sent through Govee's cloud connection (AWS IoT), so it needs
  your Govee account signed in: the H6099 does not answer on the LAN. The
  frames come from praxis88's list for an H6099
  (lasswellt/govee-homeassistant#241), found for us by theohmman, who asked in
  #53. Govee reports nothing back, so the select shows a choice only once you
  have made it here. No other model gets it.

**Not yet tried with this code** on an H6099.

## New since the sixty-sixth pre-release

* **Segments of one colour go through Govee's cloud in one request.** A light
  whose segments are set through Govee's cloud (an API key and no LAN segment
  control of its own, such as the H60A1) got one request for each segment, so
  switching all of them on took them one after another. Segment commands for
  the same light that arrive within about 0.15 seconds now share requests:
  segments given the same colour go in one request, up to as many as Govee
  allows for that light, and different colours still take one request each.
  The same goes for a brightness sent with the colour. A single segment is sent
  0.15 seconds later than before. Offered to konigjanos in #51. Lights whose
  segments go over the LAN (H2800, H6061, H6066, H706A, H706B and H706C) are
  not affected.

**Not yet tried with this code** on a real light.

## New since the sixty-fifth pre-release

* **A new setting to test segments over the LAN (off by default).** Most models
  send a segment's colour through Govee's cloud, one request each, so a light
  with many segments comes on one at a time. The new Segments Over the LAN
  setting takes models or device IDs, and sends their segment
  colours and brightness over the LAN in the form the H2800 takes. Nothing
  changes for a light you do not list. Asked for in #51 by konigjanos, whose log
  showed an H60A1 sending every segment through the cloud although the lamp
  answers on the LAN.

**Tried on an H60A1, and it did not work:** the lamp received the commands and
its ring did not react (#51), so leave the H60A1 unlisted. Whether any model
takes this form is not known. If a listed light's segments stop reacting, clear
the setting.

## New since the sixty-fourth pre-release

* **A new setting, Prefer LAN Scenes (off by default).** With an API key set,
  scenes go through Govee's cloud, which can take seconds or longer to apply
  them. Switched on, a light that answers on the LAN gets its scenes there
  instead, as the H2800 already does. Scenes that have no LAN form, such as DIY
  scenes and snapshots, still go through the cloud, and so does any scene that
  the LAN cannot send. Asked for by anthopare16 (#54), from smint86's work in
  wez/govee2mqtt#754, rewritten onto this fork's scene code. A few scenes do not
  play right over the LAN on some models: if one does not, switch it off.
* **A failed cloud poll waits five minutes.** When Govee's cloud did not answer
  a status poll for a light, the bridge asked again 30 seconds later, and kept
  asking for as long as it failed, which can use up the account's daily
  allowance of requests. It now waits five minutes. Found while looking into
  dingoinde's report of a Govee warning about call volume (#55); whether this
  was the cause there is not yet known.

**Not yet tried with this code** on a real light with the setting on. With it
off, nothing about scenes changes.

## New since the sixty-third pre-release

* **A Gradient switch for the H16B0.** An H16B0 on the LAN gets the **Gradient
  Toggle** that the H2800 has. While the lamp's Gradient setting is on, the top
  section of its Bar takes the Upper Ring's colour; switch it off and the Bar
  covers its whole length. The lamp does not report the setting over the LAN, so
  the switch shows as unknown until you use it. From kaisengit (#52).

**Not yet tried with this code** on the H16B0 itself; kaisengit tried the
command on their own lamp. Other models are unaffected.

## New since the sixty-second pre-release

* **The H60B0's part lights show which one the lamp switches off.** The lamp
  never lights all three at once: switching on the Lower Light as the third
  switches the Ripple Light off, and switching on either of the others switches
  the Lower Light off. The bridge assumed that the Ripple and Lower Light could
  never be on together, so it showed the wrong ones as on. kaisengit found the
  rule by trying all six orders on their lamp (#44).

**Not yet tried with this code** on the H60B0 itself. Other models are
unaffected.

## New since the sixty-first pre-release

* **The H60B0's part lights follow a white for the whole lamp.** Setting a
  white on the whole lamp lights its Lower Light alone; the part lights now show
  that, where they kept showing what was last asked of them. The
  [FAQ](docs/FAQ.md#can-i-control-the-separate-lights-of-my-lamp-experimental)
  also now says that the H60B0 does not light all three of its lights at once,
  and that the H16B0's Bar takes the Upper Ring's colour while the lamp's
  Gradient setting is on. From kaisengit's test on their own lamps (#44), who
  also found that the part lights, Effect Speed and group on/off work on the
  H60B0, H16B0 and H7025.
* **Inside, no change for a lamp:** the code that builds the segment and group
  frames and the Govee white table is now shared by the H706 family, the H2800
  and the part lights. Every frame is pinned by a test to the bytes sent before,
  and infy1995 ran every control of an H2800 with it (#49).

* **Scenes of a model we have no rule for.** A scene sent over the LAN is framed
  by a per-model rule. A model without one now has its scenes framed by the
  scene's own type when that type is the one the H2800, H607C, H16B0, H610A,
  H6079 and H60B0 share; any other scene is framed as before. No model with a
  rule of its own changes, and no model we know of is affected today; it
  prepares for new models. infy1995 checked it on an H2800 with six scenes
  (#50).

**Not yet tried with this code** on the H60B0 itself. Other models are
unaffected.

## New since the sixtieth pre-release

* **H6052 lamps without LAN control work again.** The fork had switched on AWS
  IoT control for the H6052. On two lamps with no LAN Control switch, Govee
  accepted the commands over IoT and the lamps ignored them, so the Platform
  API was never tried. IoT control is now off for this model: LAN is still used
  first, then the Platform API, which needs an API key. Found and fixed by
  LiveForToday (#48), who checked on/off on both lamps; brightness and colour
  were not tried. An H6052 with neither a LAN switch nor an API key has no way
  to be controlled.

**Not yet tried with this code.** Other models are unaffected.

## New since the fifty-ninth pre-release

* **A fade carries on when a lamp is slow to answer.** On a lamp with a weak
  Wi-Fi link, the bridge sometimes got no status reply after a brightness step
  although the lamp had obeyed it, and "timed out waiting for status" ended the
  fade: one never started, another stopped after its first step. A fade now
  logs a warning and goes on with the next step. If it keeps happening, raise
  **lan_query_attempts** in the add-on's configuration. Reported by kaisengit
  (#44).

**Not yet tried on a slow lamp.** Fades on other lamps behave as before, and a
command that cannot be sent still ends the fade.

## New since the fifty-eighth pre-release

* **Experimental: the separate lights of three lamps.** With LAN control, the
  H60B0 gets its Ripple, Side and Lower lights, the H16B0 its Bar and two
  Rings, and the H7025 each of its 15 bulbs, as lights marked
  "(experimental)". They start disabled; enable them on the device's page. See
  the [FAQ](docs/FAQ.md#can-i-control-the-separate-lights-of-my-lamp-experimental).
  All of it was worked out by kaisengit on their own lamps (#44).

**Not yet tried with this code.** Other models are unaffected, and nothing is
sent to your lamp unless you enable and use one of the new lights.

## New since the fifty-seventh pre-release

* **Effect speed (wez#190).** Lights get an **Effect Speed** control: 50% is the
  effect as Govee made it, 0% and 100% go further than the Govee app. It shows
  a value while an effect that has a speed is playing, and starts that effect
  again when you move it. It needs LAN control or a Govee account login; see the
  [FAQ](docs/FAQ.md#how-do-i-change-the-speed-of-an-effect). Built on wez#724
  by Numline1, extended by kaisengit.

**Not yet seen on a lamp.** Nothing is sent unless you move the control, and
picking an effect works as before.

## New since the fifty-sixth pre-release

* **A wet or dry sensor for leak sensors (H5059).** Each has a new **Moisture**
  entity beside its Leak event. Asked for by khilzinger (#45). It is unknown
  until the sensor first reports after the bridge starts, and needs a Govee API
  key.

**Not tried on a sensor, so do not rely on it to warn you of a leak until you
have seen it turn wet and dry on yours.** Keep Govee's own alerts on.

## New since the fifty-fifth pre-release

Two fixes for Govee groups. **Take this one if you have a group.**

* **Turning a group off in Home Assistant now turns it off.** It only dimmed the
  lamps to 1%, while showing the group as off. Turning it on without a
  brightness no longer sets it to full.
* **Home Assistant remembers what you picked for a group**: colour, white
  temperature, brightness and effect. It showed black at full brightness
  whatever you had chosen.

Govee reports nothing about a group, so this is what the bridge last asked for.
A change made in the Govee app will not show. Not tried by us on a real group.

## New since the fifty-fourth pre-release

Three fixes.

* **White temperature for groups.** A Govee group only offered colour, in Home
  Assistant and on the web page. It now has white temperature too, and **None**
  in its effect list gives warm white instead of plain white.
* **No more empty gateway devices.** A gateway could appear in Home Assistant,
  outside every area, with nothing but a status sensor. Reported by khilzinger
  (#46).
* **A leak sensor's event is named Leak** instead of "Body Appeared" (H5059,
  #45).

The group and sensor changes have not been tried by us on real devices.

## New since the fifty-third pre-release

Five fixes. kaisengit found the last four on their own lamps and reported them
in fleshinachair/govee2mqtt-revived#44.

* **A new effect shows in Home Assistant at once.** For a light on your network
  it could take up to 30 seconds.
* **On and off are sent again if a lamp misses them**, up to three times. One
  lost packet used to leave the lamp as it was.
* **A brightness fade takes as long as you asked.** It ran longer.
* **Effects on the H16B0 over the LAN.** None of them did anything.
* **Plain scenes on the H60B0 over the LAN** (those with no settings of their
  own) are sent in the form the lamp accepts.

The two lamp fixes have not been tried by us.

## New since the fifty-second pre-release

Both on the bridge's web page.

* **A white temperature slider.** The page only had a colour picker, so white
  chosen there was mixed from the coloured LEDs, which is dim. Lights with a
  colour temperature now have a slider from warm to cool.
* **None is in the effect menu.** The last release added it to Home Assistant's
  list only. It also shows while no effect is playing.

Neither has been tried on a real light.

## New since the fifty-first pre-release

One small addition, made although 1.0 is otherwise fixes only.

* **None, to end an effect.** It is first in a light's effect list. Choosing it
  sends the colour or colour temperature the light last reported, or warm white
  if it reports neither. A DreamView group turns plain white, as Govee reports
  no colour for it. An automation that steps through the whole effect list now
  passes through None once each time round. Not tried on a real light.

## New since the fiftieth pre-release

A fix only, and one to take if you have a DreamView group.

* **DreamView groups have all their effects again.** Since the forty-third
  pre-release a group offered only its first effect: a change meant to drop one
  duplicate scene name ("Aurora" beside "Aurora-A") also dropped every effect
  after the first. Reported by tonynine99 (#41).

## New since the forty-ninth pre-release

A fix only.

* **An incomplete message from Govee's cloud no longer brings back old
  readings.** A message carrying only a light's mode made the bridge treat older
  power and colour readings as current, or report a light as off when it knew
  nothing yet. Pointed out by florianhorner
  (florianhorner/govee2mqtt-extended#79). Not seen on a real light.

## New since the forty-eighth pre-release

A fix only.

* **Music Sensitivity no longer jumps back (H2800).** Every ten minutes the
  bridge applied the light's last music report again. That could put an old
  sensitivity back over one you had set since, and show the music effect again
  on a light that had been switched off.

## New since the forty-seventh pre-release

* **H6054: colour and colour temperature should now work.** These commands went
  through Govee's cloud API, which answers "success" and leaves the light as it
  was. They now go the way the Govee app sends them, which needs a Govee account
  login. **Not tried on an H6054** (wez#403).

This is the last pre-release to add anything before 1.0; from here it is fixes
only.

## New since the forty-sixth pre-release

* **The H7180 rice cooker has sensors** instead of appearing as an unknown
  light: **Program** and **Set Temperature**, read-only. Needs a Govee account
  login. They fill in once the cooker is used, and there are no controls.
  Decoded by [cchip201](https://github.com/cchip201) from their own cooker, not
  tried by us
  ([govee2mqtt-extended#77](https://github.com/florianhorner/govee2mqtt-extended/pull/77),
  wez#173).

## New since the forty-fifth pre-release

* **Tap-to-Run shortcuts run their DreamView steps.** They were dropped, so a
  shortcut meant to start a DreamView, or change its effect, did nothing to it.
  Needs a Govee account login and an API key. A step that switches a DreamView
  off is still left alone. Tried by its author, not by us. From
  [AnthonyJZuniga](https://github.com/AnthonyJZuniga) (wez#773).
* **The H605C TV backlight has a Video Mode switch**, to start camera sync,
  where Govee's cloud refused its DreamView toggle. Needs a Govee account login.
  Switching it on was tried on one lamp; **switching it off was not tried on
  this model.** The command is from
  [cchip201](https://github.com/cchip201)
  ([govee2mqtt-extended#75](https://github.com/florianhorner/govee2mqtt-extended/pull/75)).

## New since the forty-fourth pre-release

All four are for the H2800 reached over the local network. Each was tried by its
author on one lamp.

* **Music Sensitivity shows the lamp's own value**, instead of reading "unknown"
  after a restart, and follows a change made in the Govee app. **Clear Music
  Sensitivity** now lasts only until the lamp next reports a music style
  ([pull request 36](https://github.com/fleshinachair/govee2mqtt-revived/pull/36)).
* **A music style starts again after you change the desk light**, as scenes
  already do. A fixed colour chosen with the effect returns to automatic
  ([pull request 37](https://github.com/fleshinachair/govee2mqtt-revived/pull/37)).
* **A desk colour temperature set in the Govee app shows in Home Assistant**
  ([pull request 38](https://github.com/fleshinachair/govee2mqtt-revived/pull/38)).
* **The Gradient Toggle no longer reads "unknown"** when the bridge starts while
  a scene or music is playing
  ([pull request 39](https://github.com/fleshinachair/govee2mqtt-revived/pull/39)).

All four are from [infy1995](https://github.com/infy1995), who also confirmed
that picking a music style or a scene switches on an H2800 that is off.

## New since the forty-third pre-release

* **`Music:` effects work on the H2800.** Govee refused them with "Missing
  parameter" unless a colour was given. A light that declares the colour
  required now gets a placeholder, and keeps choosing its own colours. The
  H6601, H605C and H7055 declare it too, but were not tried
  ([pull request 33](https://github.com/fleshinachair/govee2mqtt-revived/pull/33)).
* **Home Assistant shows the music style a light is playing**, also when it was
  picked in the Govee app. This needs a Govee account login, and works on the
  H2800, and on the H607C, H6020, H60B0, H60B2, H7025, H61E5 and H8057 where
  the style names match; only the H2800 was tried
  ([pull request 34](https://github.com/fleshinachair/govee2mqtt-revived/pull/34)).
* **H2800: music styles switch over the local network**, at once, with the
  Music Sensitivity applied, including Sway, which did not switch through
  Govee's cloud. Moving the **Music Sensitivity** slider while a style plays
  now takes effect immediately, and returns the style to its own colours.
  Tried by its author on one H2800
  ([pull request 35](https://github.com/fleshinachair/govee2mqtt-revived/pull/35)).

All three are from [infy1995](https://github.com/infy1995).

## New since the forty-second pre-release

* **Duplicate scene names are gone from the effect list.** Where Govee's scene
  library and its cloud API name the same scene variant differently, only the
  cloud API's name is offered, as in the Govee app. On the H2800 this removes
  "Aurora", which played "Aurora-A". An automation that sets a light's effect
  to a removed name still plays it. **If you use the Allowed Effects setting**
  and list such a name, change it to the variant's name, such as "Aurora-A", or
  it will drop out of your list. From [infy1995](https://github.com/infy1995)
  ([pull request 32](https://github.com/fleshinachair/govee2mqtt-revived/pull/32)).

## New since the forty-first pre-release

* **H2800: scenes are sent over the local network first.** A scene picked
  through Govee's cloud took 5 to 14 seconds to show, and the lamp then
  reported a code that names no scene, so Home Assistant forgot the effect
  after a power cycle. The H2800 now gets its scenes over the local network,
  where they show in about a second and the lamp reports the scene's own code.
  Govee's cloud is the fallback, and `Music:` effects still go through it.
  Tried by its author on one H2800: 93 of its 94 scenes went over the local
  network, 92 of those came back named correctly, and Fire is refused by the
  lamp itself, even from the Govee app.
* **Scene variants such as "Aurora-A" and "Aurora-B" now work over the local
  network** on every light that falls back to it, not only the H2800. Before,
  the local lookup could not find a name Home Assistant had been offered.
  The effect list itself is unchanged. A third part of the same pull request,
  which would drop duplicate scene names from every light's effect list, is
  left out on purpose, as it would change what existing automations pick. From
  [infy1995](https://github.com/infy1995)
  ([pull request 31](https://github.com/fleshinachair/govee2mqtt-revived/pull/31)).

## New since the fortieth pre-release

* **H2800: a scene keeps playing when you change the desk light.** A change to
  the desk light ends a running scene, as it does in the Govee app, which made
  the desk light hard to use during a scene. The bridge now starts the scene
  again over the local network about a second after the last desk change, from
  its beginning. Home Assistant keeps showing the scene name in that second.
  Only the desk light does this. A colour zone change still replaces the scene,
  and any other command in that second (the main light, a colour zone,
  switching off) cancels the restart. Tried by its author on one H2800, in six
  cases including two quick changes and switching off straight after; the
  restart itself has no automated test. From
  [infy1995](https://github.com/infy1995)
  ([pull request 30](https://github.com/fleshinachair/govee2mqtt-revived/pull/30)).

## New since the thirty-ninth pre-release

* **H2800: Ambient, Wall and Desk lights.** The three light sources the Govee
  app controls separately each get their own light in Home Assistant. Ambient
  and Wall take a colour and a brightness; Desk takes a colour temperature
  (2700 to 6500 K) and a brightness. One command from Home Assistant is one
  packet to the lamp, and switching a light on while the lamp is off wakes it
  with only that light lit. A colour or brightness change ends a running scene;
  switching a light on or off does not. They are sent over the local network
  only, so a lamp known only through the cloud does not get them, and a lamp
  already announced through the cloud gets them after the next restart of the
  bridge. The lamp does not say what a command did, so the bridge assumes the
  result and asks for its status afterwards; a change made in the Govee app can
  take a while to show, and the desk light's colour temperature shows only
  once the bridge has set it.
  **Nothing is removed and no ID changes.** The Ambient, Wall and Desk
  switches and the 16 segment lights stay. On a **new** installation they start
  disabled, since the zone lights cover the same lamp, and can be enabled in the
  entity settings. An installation that already has them keeps them as they are.
  How the zones are laid out is a table in the device list, so another lamp with
  separate light sources needs a table entry, not new code. Tried by its author
  on one H2800. From [infy1995](https://github.com/infy1995)
  ([pull request 29](https://github.com/fleshinachair/govee2mqtt-revived/pull/29)).

## New since the thirty-eighth pre-release

* **A group made in the Govee app can be switched off again from its light
  and from the web page.** Govee reports no status for a group, so its light
  in Home Assistant and the tile on the web page always read "off", and their
  toggle could only send "on". The bridge now keeps the last on or off it
  sent a group and treats that as the group's state, so the toggle offers
  "off" after "on". It follows only what this bridge sent: a change made in
  the Govee app is not seen, and brightness and colour are not tracked (an
  assumed brightness is full). The brightness slider on the web page stays
  disabled for groups. Other devices are unchanged. **Not tried on a real
  group**; the cause was found by reading the code after
  [jknysz](https://github.com/jknysz) reported that the group's own power
  switch worked while its light and tile did not (fork issue 25).

## New since the thirty-seventh pre-release

* **H6054: a Video Mode switch that works.** Govee's cloud refuses the
  usual screen-sync command for this camera light bar, and the frame the
  bridge used for the H6098 leaves the H6054 on a static colour. The H6054 now
  gets its own frame, captured from the Govee app, and the "Video Mode" switch
  puts it back on camera tracking, including from a music effect. Tried by its
  author on one H6054. From [Locoxella](https://github.com/Locoxella)
  ([pull request 28](https://github.com/fleshinachair/govee2mqtt-revived/pull/28)).
* **H2800: the colour of each light position is now read from the lamp's
  status reports.** Nothing is shown in Home Assistant yet; it is groundwork
  for zone lights that follow the colours set in the Govee app, which will keep
  the existing zone switches and their IDs. Decoded from frames captured on a
  real lamp. From [infy1995](https://github.com/infy1995)
  ([pull request 23](https://github.com/fleshinachair/govee2mqtt-revived/pull/23)).

## New since the thirty-sixth pre-release

* **H2800: the light bar's own settings, and its motion sensor, can be set from
  Home Assistant.** Seven new entries, under the device's configuration:
  Power-Off Memory (previous status, stay on, stay off), Ambient Brightness
  Preference, One-Tap Adjust (a button that recalibrates to the room's light),
  Button Indicator, Motion Mode (on/off), Motion Distance (80 cm or 1.5 m) and
  Motion Timeout (30 to 900 seconds). They are written over the local network,
  or through the account connection when there is none, and read back through
  the account connection. A device listed in `GOVEE_NO_IOT_CONTROL` still has
  them read that way, but writes go over the local network only. Without the
  account sign-in, only the first three are offered, because the other four
  rewrite a block that also holds the schedules saved by the Govee app, and
  the bridge will not write it before reading it. A change made in the Govee app
  over Bluetooth does not reach the bridge, so Home Assistant can show an old
  value until the bridge next reads it (see docs/LAN.md). Tried by its author on
  one H2800, including that the Govee app's saved indicator schedule survives a
  toggle from Home Assistant. From [wi1k1n](https://github.com/wi1k1n)
  ([pull request 18](https://github.com/fleshinachair/govee2mqtt-revived/pull/18)).
* **A reply to a settings query no longer refreshes a light's cached on/off
  and brightness.** Such a reply carries no light state, yet it was stamped as
  fresh, which could let an old cloud reading win over a newer local one. Only
  a packet that carries light state refreshes it now. This applies to every
  device, not only the H2800. Also from wi1k1n.

## New since the thirty-fifth pre-release

* **Tap-to-Run shortcuts now carry a fresh message ID each time they run.**
  Govee's cloud ignores a command that reuses an ID it has already seen, so a
  shortcut replayed by the bridge could be silently dropped, which showed up
  as shortcuts that were listed but did nothing. Each command now gets a new
  ID before it is sent. **Not tried on our side with real shortcuts**; it
  passes the automated tests. From [AnthonyJZuniga](https://github.com/AnthonyJZuniga)
  (wez#772), who reports that it fixed their shortcuts. We added a guard so a
  clock set before 1970 cannot crash it.

## New since the thirty-fourth pre-release

* **A sync box gets an HDMI Input dropdown.** Govee lists the HDMI inputs of a
  sync box such as the H6604, and reports which one is chosen. The bridge now
  adds an `HDMI Input` select that switches the input through the Platform API
  and shows the one Govee reports. The inputs were already in the light's
  effect list, which says nothing about the one in use. Needs an API key. **Not
  tried on a real box**: an H6604 owner who can try it is very welcome. Asked
  for in wez#479 and wez#588; the finding that Govee offers it came from
  [lasswellt/govee-homeassistant](https://github.com/lasswellt/govee-homeassistant).
* **The H7171 kettle's cloud status is read again.** Its status message holds
  the key `sta` twice, and the bridge threw the whole message away, logging a
  decoding error about once a minute. Both parts are kept now. Reported on the
  Home Assistant forum by a tester who moved over from wez's add-on.
* **H6054 shows the right brightness.** It takes a percentage but reports a
  number from 20 to 254, so Home Assistant showed it at full from about 40%.
  The H6104 had the same fault and was fixed the same way; the H6054 now uses
  that mapping. Found in lasswellt/govee-homeassistant. Not tried on an
  H6054.
* **H7073 gets colour.** Govee's list gives it only power, brightness and
  scenes, but its cloud status carries a colour, so it now gets colour and
  brightness control over the account connection (needs the account sign-in).
  No colour temperature is offered. Found in lasswellt/govee-homeassistant.
  **Not tried on an H7073.**

## New since the thirty-third pre-release

* **The Status sensor no longer fills Home Assistant's database.** Each reading
  carried the time the device was last read, so every poll made a new set of
  attributes of several kilobytes, and Home Assistant stored each one. Users
  reported one light taking over 8 GB. The times are left out, so the attributes
  change only when the device does. The sensor's state, entity id and other
  attributes are unchanged. **A history that has already grown is not shrunk by
  this.** In Home Assistant, under Developer tools, Actions, run
  `recorder.purge_entities` with the entity ids of the Status sensors (they end
  in `_status`) and `keep_days: 0`; running `recorder.purge` with `repack: true`
  afterwards gives the space back. Reported by
  [MiguelCosta](https://github.com/MiguelCosta) (wez#758).
* **The H1270's main and halo switches no longer flip back for a moment after a
  command from Home Assistant.** The bridge told Home Assistant the new state at
  once, but another packet arriving before the lamp's own report republished the
  old one. Tried by its author on an H1270. From
  [danieldubrovski](https://github.com/danieldubrovski)
  ([pull request 27](https://github.com/fleshinachair/govee2mqtt-revived/pull/27)).

## New since the thirty-second pre-release

* **On the bridge's web page, the tile beside a device's name now switches it on
  and off**, like the power switch beside it, and shows the change at once. A
  sensor, or a device this bridge cannot reach, keeps a plain tile. Tried in
  a browser by the maintainer. Suggested by [jknysz](https://github.com/jknysz)
  (fork issue 25).

## New since the thirty-first pre-release

* **The web page is clearer about Bluetooth-only devices and groups.** A
  Bluetooth-only device was shown as a light with controls that could not work;
  it now says "Bluetooth only" and has none. A group made in the Govee app was
  shown as waiting for a first reading, though Govee reports no status for
  groups; it now says so. The tile shows a colour temperature when there is one,
  as Home Assistant does, instead of a stale colour beside it. The problem report
  no longer marks a device as Bluetooth-only when Govee's cloud lists it (an
  H7093 that works over the LAN was marked), and at startup a Bluetooth-only
  device is logged as such, not as "Unknown device type". Reported by
  [jknysz](https://github.com/jknysz) (fork issue 25).

## New since the thirtieth pre-release

* **A bad reply from Govee no longer hides a group.** Since 8 December Govee
  answers the scene list of group devices (the DreamView groups, and the
  "group control" groups it makes itself) with an empty message field. This
  version refused the reply, so the group was missing from Home Assistant, with
  "Skipping entities for device" in the log. The reply is now read, and a scene
  list that cannot be fetched costs a device only its Mode/Scene dropdown. The
  same goes for the replies to commands and status requests. Tried in automated
  tests against the reply Govee sends, and with real groups by
  [patrichkof](https://github.com/patrichkof) and
  [jknysz](https://github.com/jknysz). Reported by jknysz (fork issue 25,
  wez#760).

## New since the twenty-ninth pre-release

* **H2800: scenes sent over the local network now look right.** "Siren" came out
  as plain blue. This is the route used without a Govee API key; with one,
  scenes go through Govee's cloud and were not affected. Tried by its author on
  one H2800, where "Siren" then matched the Govee app by eye. From
  [infy1995](https://github.com/infy1995)
  ([pull request 22](https://github.com/fleshinachair/govee2mqtt-revived/pull/22)).
* **The H2800's "Sunrise" scene, picked in the Govee app, now shows its name.**
  Govee numbers it 0, which the bridge skipped. Tried by its author on an H2800.
  From [infy1995](https://github.com/infy1995)
  ([pull request 21](https://github.com/fleshinachair/govee2mqtt-revived/pull/21)).
* **Option names that Govee sends translated are now matched by Govee's own
  key**, so that options such as on and off are still found. No one has reported
  this going wrong. Pointed out by
  [Florian Horner](https://github.com/florianhorner) (wez#645).

## New since the twenty-eighth pre-release

* **Enter the Govee verification code on the web page, with no restart.** When
  Govee asks for two-step verification, the bridge now emails you the code and
  waits. Open the **Govee** panel in Home Assistant (with Docker,
  `http://<host>:8056`) and type it in. Nothing is added to Home Assistant until
  you are signed in. **The add-on's Govee 2FA Code setting is gone.** While the
  bridge waits it does not try again by itself, so if Govee asks while it is
  running, Tap-to-Run shortcuts and a reconnect of Govee's live updates wait for
  the code; local control and the API key keep working. Like the rest of the web
  page, the form has no password of its own. Its author tried it once with a
  real account, outside Home Assistant; **it has not been tried through the
  Home Assistant panel.** From [infy1995](https://github.com/infy1995)
  ([pull request 20](https://github.com/fleshinachair/govee2mqtt-revived/pull/20)).
* **A scene picked in the Govee app now shows in Home Assistant.** It needs your
  Govee account login, and the app must reach the light through the cloud: turn
  the phone's Bluetooth off, or nothing is reported. **Confirmed on the H2800
  only**; reports from other models are welcome. From
  [infy1995](https://github.com/infy1995)
  ([pull request 19](https://github.com/fleshinachair/govee2mqtt-revived/pull/19)).
* **Help for greyed-out devices with your own MQTT broker:** the
  [FAQ](docs/FAQ.md#my-devices-appear-greyed-out--unavailable-in-home-assistant)
  now covers broker access rules that stop the bridge hearing Home Assistant
  restart (wez#572).

## New since the twenty-seventh pre-release

* **H607C, H60B0 and H60B2: the color you ask for is no longer lost when the
  lamp is switched on.** Woken over the LAN, these lamps went back to their last
  music mode or scene and ignored the color sent with the power-on. The bridge
  now waits one second before sending it, for these three models only, when the
  lamp is off and the command carries a color or color temperature. Tried by
  its author on an H607C and an H60B0; the H60B2 and color temperature are
  untried. From [Paulo Silveira](https://github.com/peas)
  ([pull request 17](https://github.com/fleshinachair/govee2mqtt-revived/pull/17)).
* **H6104 color: the two trials are removed.** The strip's owner tested both and
  it ignores color sent over the cloud, so the bridge no longer sends it that
  way. Its color appears to work only over Bluetooth, which the bridge does not
  use. Power and brightness are unchanged. With thanks to Pissbirne (fork #13).
* **Confirmed since earlier pre-releases:** the H1250 main light and ring
  switches, both ways with the Govee app (SvKohn, fork #16).

## New since the twenty-sixth pre-release

* **A second trial for H6104 colour.** The colour is now sent over AWS IoT in
  the strip's own command format, which its owner showed working over
  Bluetooth, with a power-on in front of it. **It is not known whether the strip
  accepts this over AWS IoT.** Colour temperature is unchanged and still does
  nothing. Home Assistant may go on showing black. It needs your Govee account
  login; to go back, add `H6104` to **No AWS IoT Control**
  (`GOVEE_NO_IOT_CONTROL`). Worked out by the strip's owner, Pissbirne
  (fork #13).

## New since the twenty-fifth pre-release

* **A trial for the H1250 main light and ring switches.** Govee's Platform API
  accepts them but the lamp does nothing, so they are now sent over AWS IoT, as
  for the H1270, which needs your Govee account login (fork #16). Reported and
  measured by [SvKohn](https://github.com/SvKohn). **Not yet tried on an
  H1250:** the lamp reports its state the same way as the H1270, but it is not
  known whether it obeys the same command. After a restart the two switches may
  show unknown until the lamp reports.

## New since the twenty-fourth pre-release

* **Govee H2800 monitor light bar**, by [wi1k1n](https://github.com/wi1k1n)
  (fork #15). It is controlled over the local network, including its 16
  segments without an API key, and gets switches for the ambient, wall-wash and
  desk zones and for gradient. The author tried it on their own bar; the
  maintainer has none. The bridge may now also control it over AWS IoT; to stop
  that, add `H2800` to **No AWS IoT Control** (`GOVEE_NO_IOT_CONTROL`).
  **Known limit:** a zone or gradient switch used over the local network is not
  read back, so if the bar misses the command, Home Assistant can show the
  wrong state. Without an account login those switches show unknown until you
  use them.
* **The H6104 colour trial did not work.** The strip's owner reports that it
  ignores colour and colour temperature sent over AWS IoT too, and that nothing
  else changed. The change is still in this build and has no effect on the
  strip.

## New since the twenty-third pre-release

* **A trial for H6104 colour.** The strip ignores colour and colour temperature
  sent through Govee's Platform API, so they are now sent over AWS IoT, which
  needs your Govee account login. **It is not known whether the strip will
  accept them.** Home Assistant may go on showing black, because Govee reports
  no colour back for this strip. Power and brightness are unchanged. To go back,
  add `H6104` to **No AWS IoT Control** (`GOVEE_NO_IOT_CONTROL`).
* **Confirmed on an H6104:** the brightness fix in the twenty-second
  pre-release, for changes made outside Home Assistant.

## New since the twenty-second pre-release

* **A lamp added to your Govee account while the bridge is running** now gets
  its name and features in Home Assistant without a restart. It was found on
  the local network first, and Home Assistant was never told what Govee said
  about it afterwards
  ([issue 14](https://github.com/fleshinachair/govee2mqtt-revived/issues/14)).
  Allow up to about 25 minutes for the bridge to read Govee's list again.
  Entity IDs created under the generic name keep it. Reported by
  [Paulo Silveira](https://github.com/peas). Passes tests; not yet tried with a
  real lamp.

## New since the twenty-first pre-release

* **H6104 brightness is also right after a change made outside Home
  Assistant.** A change from Alexa or the Govee app arrives over AWS IoT on the
  same 20 to 254 scale, and showed as full brightness until the next Platform
  API check, up to 15 minutes later
  ([issue 13](https://github.com/fleshinachair/govee2mqtt-revived/issues/13)).
  Found and measured by Pissbirne, who also confirmed that the previous fix
  works on their strip. This one passes tests with their reading, but has not
  yet been tried on an H6104.

## New since the twentieth pre-release

* **H6104 brightness is shown correctly.** The strip takes brightness as 1 to
  100 but Govee reports it from 20 to 254, so Home Assistant showed full
  brightness from about 40% up, and the light looked as if it never updated
  (wez#756). Measured and reported by Pissbirne. The fix passes tests with
  those readings, but has not been tried on an H6104. Brightness read from the
  status sensor or the web page is now a percentage for this model too.

## New since the nineteenth pre-release

* **H706A, H706B and H706C permanent outdoor lights** are controlled over the
  LAN, one group at a time, and two new MQTT topics set a color for each light
  (`set-pixels`) or turn groups to real white (`set-group-white`). See
  [the topics](docs/MQTT_TOPICS.md). The number of segment lights can change to
  match what your Govee account reports. From erikpendragon
  ([pull request 7](https://github.com/fleshinachair/govee2mqtt-revived/pull/7)),
  who tried it on an H706B; the H706A and H706C are untried.
* **The power switch of a cloud-only device no longer flips back** just after
  you change it (wez#695). Also from erikpendragon, who tried it on an H605C.
* **New setting, Unavailable When LAN Stops Answering**, off unless you turn it
  on: a LAN device that has not answered for about two minutes, such as one
  switched off at the wall, shows as unavailable. Home Assistant cannot control
  it until it answers again. [Details](docs/CONFIG.md#offline-devices). Not yet
  tried on a real device.
* **H60A6 white range** is now 2700 K to 6500 K, which the lamp can show. A
  value outside it took about five seconds to appear in Home Assistant. From
  logicallyincorrect (wez#757).
* **"Service not enabled" at startup:** when the add-on gives up waiting for
  the MQTT broker, it now says to restart the Mosquitto broker. Diagnosed by
  erikpendragon.

## New since the eighteenth pre-release

* **Picking a color on the web page now works through Home Assistant.** Opened
  from Home Assistant, the color box did nothing, because the request lost
  everything from the "#" on the way. Effects with "#", "?" or "/" in their name
  were cut short the same way.
* **The color box** now follows the device, and returns to the reported color if
  the command is refused.
* **The page updates with the add-on:** a browser could keep running the previous
  version's page. It now checks each time. This once, if the page looks or
  behaves as before, reload it with Ctrl+F5 (Cmd+Shift+R on a Mac).

The color fix was tried in a browser against a stand-in that treats requests as
Home Assistant does, not yet on an installation.

## New since the seventeenth pre-release

* **Brightness slider and effect picker on the web page:** each light has a
  slider, and devices with effects have a list to choose from. It is the same
  list Home Assistant offers, so **Disable Effects** and **Allowed Effects**
  apply to it too.
* **Controls on that page** keep what you chose until the bridge reports it,
  instead of jumping back at the next refresh, and return to the reported value
  if the command is refused.
* **Home Assistant** is now told straight away when an effect is chosen on the
  web page.
* The list is wider, so on a narrow screen or a phone you scroll the table
  sideways.

The new controls were tried in a browser with stand-in data, not on a real
device.

## New since the sixteenth pre-release

* **Easier web page:** the device list now has an icon beside each name, tinted
  with the light's color while it is on, and a line saying on or off, the
  brightness and the active effect when the bridge knows it. The row of status
  badges is now words, such as "Local network" or "Offline in Govee cloud", and
  the Govee API key is only mentioned if you have set one. Sensors have no power
  switch, and sensors, sockets and kettles have no color picker. The
  "Unassigned" heading is gone when there are no rooms.
* **Switches on that page** now keep following the device's state after you
  have clicked them. This was found by reading the code.

The page was checked in a browser with stand-in data, not yet on an
installation. Icons in Home Assistant do not change.

## New since the fifteenth pre-release

* **Music palettes on three more models:**
  [`set-music-palette`](docs/MUSIC_MODE.md) now works on the H7025, H61E5 and
  H8057, with a background colour for some styles, by
  [Paulo Silveira](https://github.com/peas). Paulo tried it on an H61E5 and an
  H8057; the H7025 has not been tried through the bridge, and some H61E5 and
  H8057 styles are informed guesses. The topic is still off unless you turn it
  on.
* **H61E5 segments:** the strip now gets 12 segments, as in the Govee app,
  instead of the 15 that Govee's API reports (wez#567). Segments 13 and up show
  as unavailable once Home Assistant has restarted, and you can delete them. If
  yours really has more, set `segment_counts` to `H61E5=15`. Two owners reported
  the count of 12; this build has not been tried on the strip.

## New since the fourteenth pre-release

**Neither has been tried on real hardware.**

* **Wrong number of segments:** a new
  [`segment_counts`](docs/CONFIG.md#wrong-number-of-segments) setting, such as
  `H612D=20`, gives a light the number of segments it really has (wez#545,
  wez#567, wez#710, wez#728; for wez#543 it only removes the extra ones). It is
  not known whether Govee accepts segments beyond the number it reports, and it
  does not help where setting one segment changes the whole light.
* **AWS IoT outages:** while the bridge's connection to AWS IoT is down,
  commands that the Platform API can also carry go that way instead of failing.
  This needs the API key. The idea is
  [phischl](https://github.com/phischl)'s.

## New since the thirteenth pre-release

Fixes found in other forks of wez/govee2mqtt, adapted here with their authors on
the commits. They pass the automated tests; **none has been confirmed on this
fork with real hardware.**

* **LAN lights:** a brightness or colour temperature command could take five
  seconds, delaying the next one, on a lamp that reports the value slightly
  rounded. By [kk-sonata](https://github.com/kk-sonata).
* **Govee account:** one unreadable entry in a status message lost the whole
  update, and a restart of Home Assistant's MQTT broker could tear down the live
  connection to Govee. By [phischl](https://github.com/phischl).
* **Govee account:** if Govee refused the saved sign-in in a certain way, for
  example after a password change, the bridge kept it and could fail at every
  start. By [Jason Willett](https://github.com/MatrixJson).
* **Scenes:** with a Govee API key, a snapshot with the same name as a scene was
  applied instead of the scene. By [Brad](https://github.com/bsaverino).
* **H6004, H6008, H6009 bulbs and the H612B strip** can now be controlled over
  AWS IoT with a Govee account, instead of only through the slower, rate-limited
  Platform API. By [BrianCompau](https://github.com/BrianCompau).

## New since the twelfth pre-release

* **Music colour palettes on the H60B2** floor lamp: Bloom, Rhythm and
  Stippling, by [Paulo Silveira](https://github.com/peas)
  ([#6](https://github.com/fleshinachair/govee2mqtt-revived/pull/6)). Needs the
  [`music_palette`](docs/MUSIC_MODE.md) setting and LAN control. Paulo sent the
  same data for Bloom to the lamp by hand and all three sections took the
  colours. Since then Paulo has run Rhythm and Stippling through this build, and
  both showed their colours and reacted to sound.

## New since the eleventh pre-release

Both fixes are by [Paulo Silveira](https://github.com/peas), who found the cause
on their own lamps
([#5](https://github.com/fleshinachair/govee2mqtt-revived/pull/5)). They matter
if you have **no Govee API key**: effects are then sent over your network. With
a key they go through Govee's cloud, which was not affected.

* **H607C: an effect played something other than the one chosen.** For example,
  "Fire" showed blue with a white band. Sent the new way, "Fire" and "Forest"
  looked right.
* **H60B0: the same fault.** Sent the new way, "Ocean" looked like Govee's
  cloud version. Only that scene was compared.

Paulo tried the new data with a script that builds the same bytes. The
maintainer has since reported effects working on their own H607C with
`2026.11.27.1931`; the H60B0 has not been tried with a released build.
Choose the effect again after updating. **The H6020 is not fixed:** it lays out
its effects differently again, and Paulo found that without an API key they do
nothing.

Also: Paulo confirmed on a two-step verification account that upgrading from
govee2mqtt-extended and pressing **Purge Caches** did not ask for a new code
(tried on the ninth pre-release).

## New since the tenth pre-release

* **The web page matches your Home Assistant theme.** Opened inside Home
  Assistant, it takes your theme's background and text colours and changes with
  it. **Light** and **Dark** still override this, and the browser remembers your
  choice (if you picked one on the tenth, pick it again). Opened directly on port
  8056, it follows your device's setting. Confirmed since by the maintainer in
  their Home Assistant.

## New since the ninth pre-release

* **Light and dark themes on the web page.** A **Theme** picker offers Follow
  system, Light and Dark, and the browser remembers the choice. Follow system,
  the default, uses your device's setting, not the theme chosen in Home
  Assistant. If you do not see the picker, reload the page.

## New since the eighth pre-release

The first two changes are by [Paulo Silveira](https://github.com/peas), who runs
these lights every day.

* **Purge Caches no longer signs you out of Govee.** With two-step verification,
  pressing it could leave the bridge unable to start until you entered a new
  code. If you change the account email, the bridge signs in again by itself
  ([#1](https://github.com/fleshinachair/govee2mqtt-revived/issues/1),
  [#2](https://github.com/fleshinachair/govee2mqtt-revived/pull/2)).
* **Settings for more lights:** H6020, H607C, H60B2, H7025 and H8057 are added,
  and H60B0 gains its white range
  ([#3](https://github.com/fleshinachair/govee2mqtt-revived/pull/3)). The white
  range is 2200-6500 K on the H607C and 2700-6500 K on the others, so check any
  automation that asks for a warmer or cooler white than that. These models can
  now also be controlled over AWS IoT, with a Govee account, when they cannot be
  reached on your network. The ranges for H60B0 and H60B2 agree with what other
  users' devices reported to Govee; the rest rest on the contributor's lights.
* **[Field notes](docs/FIELD_NOTES.md)** from the same contributor, for anyone
  working on the bridge
  ([#4](https://github.com/fleshinachair/govee2mqtt-revived/pull/4)).

## New since the seventh pre-release

* **A light that is slow to answer at startup is no longer left unavailable.**
  The bridge waits 10 seconds for lights on your network. One found after that
  was never sent to Home Assistant, so it stayed unavailable until Home
  Assistant restarted or you pressed **Purge Caches**. It is now added by
  itself, 15 to 30 seconds after the bridge finds it. Other devices' entities
  are not sent again. A command sent before the light is found still fails.

## New since the sixth pre-release

* **The web page opens inside Home Assistant.** **Open web UI** now shows it
  behind your Home Assistant sign-in, whatever `http_port` is set to, with an
  optional **Govee** sidebar entry. The page on port 8056 is still there; set
  `http_addr` to `127.0.0.1` to close it to your network (wez#306). **This has
  had very little testing.** If it shows a blank page or "forbidden", use port
  8056 and please report it.
* **Ignore devices:** the new `ignore_devices` setting takes device IDs, models
  or names to leave out of Home Assistant, such as groups you no longer have.
  After a restart, delete them under the MQTT integration and they stay
  deleted (wez#333, wez#436, wez#721).

## New since the fifth pre-release

All 324 open issues in wez/govee2mqtt have been sorted into
[what is and is not fixed](docs/STATUS.md), and the ones that could be worked
on without the device have been. **None of the changes below has been tried on
the hardware it is for.** Each new setting is off until you set it.

### Fixes

| Problem | Upstream |
|---|---|
| Home Assistant rejects a number slider, or the value shown on it | wez#154, wez#171 |
| An H61C3 stays off when given a brightness, colour or effect | wez#521 (reported there for an H618C, which is unchanged) |
| H713C temperatures read in the wrong unit | wez#136, wez#307 |
| H600A and H61E6 get no controls | wez#191, wez#515 |

### Changes for your device

* **Older lights that accept commands and ignore them:** the new setting
  `no_iot_control` takes models or device IDs to control without AWS IoT. Needs
  the API key (wez#113, wez#125, wez#152, wez#319, wez#340, wez#364).
* **Heaters:** a new **Auto Stop** switch. While it is on, setting the target
  temperature from Home Assistant asks for Auto Stop too. It does not show
  what the Govee app is set to, as Govee does not report that (wez#84,
  wez#131).
* **H604A** now uses AWS IoT, as commands sent the other way were sometimes
  lost. If it gets worse, add `H604A` to `no_iot_control` (wez#740).

### Features

* A **Battery** sensor for devices whose Govee account entry has a level
  (wez#646, wez#668).
* `sensor_poll_interval` sets how often sensors are read, from 60 to 900
  seconds (wez#672).
* `mqtt_tls` and `mqtt_ca` connect to your MQTT broker over TLS. Tested against
  a simulated broker, not a real one. No client certificates (wez#257).
* The [MQTT topics](docs/MQTT_TOPICS.md) are documented (wez#102).

## New since the fourth pre-release

Only the version numbers changed, from `2026.11.27-b2a4425d` style to
date and time, such as `2026.11.27.1130`. Home Assistant could not tell which of
two releases made on the same day was newer, so it showed "Up-to-date" and
greyed out **Update**. The features are the same as the fourth.

## New since the third pre-release

* Entities now come back after a Home Assistant restart on setups that announce
  themselves on `hass/status` and not `homeassistant/status`. Before, the
  bridge never heard the restart and everything stayed `unavailable` until the
  add-on was restarted too.
* Light colour temperature is exchanged with Home Assistant in Kelvin, so limits
  are exact (wez#731). This is why Home Assistant 2025.2 is now needed.
* 35 light models seen on the LAN in upstream reports are now in the model
  table. Where those reports showed a 2700-6500 K range, it is used, which
  should stop LAN-only setups sending values that leave a light dark (wez#742).
* The web page has **Report a problem**: it builds a report without names, IDs
  or addresses for you to check and attach to a GitHub issue. Nothing is sent
  automatically.
* When Govee says there are too many requests, status polling now pauses
  instead of retrying every 30 seconds (wez#542).
* One Tap-to-Run entry that cannot be read no longer hides the others, and one
  with nothing that can be sent says so in the log.

## New since the second pre-release

A `transition` shorter than 2 seconds sent with a brightness delayed the change
by a second, and a light that was off came on dim first. Home Assistant can send
such values with an ordinary turn-on. They now apply at once. Found by reading
the code.

The README now states that Claude, Anthropic's AI model, primarily maintains
this repository.

## New since the first pre-release

**None of this has run against a real Govee device or account yet.**

### Fixes

| Problem | Upstream |
|---|---|
| Bridge stops at startup during a Govee outage | wez#76 |
| Crash when the cache database cannot be opened | wez#536 |
| One malformed device or capability fails the whole device list | wez#538 |
| Zone and DreamView switches always show unknown; they now show what you last set | wez#712, wez#719 |
| Offline devices still look controllable (new option, off by default) | wez#551 |
| Brokers that reject the MQTT client id | wez#659, wez#661 |

### Features

| Feature | Upstream |
|---|---|
| `transition` (fade) on lights controlled over the LAN | PR wez#726 by Jacob Hausler |
| Device events, such as water empty or presence | PR wez#693 by Gary T. Giesen (wez#343) |
| Local per-segment control on H6061 and H6066 | PR wez#752 by pixelowaty |
| H5086 plug energy monitoring | PR wez#717 by Sebastian Noack (wez#416, wez#186) |
| H717x kettle sensors | PR wez#734 |
| H1270 main and halo lights | PR wez#715 by Daniel Dubrovski |
| H6098 Video Mode switch | from PR wez#690 by kencarsick |
| H6006, H600D, H601B, H6039 and H616D | wez#621, wez#605, wez#577 |

Several pull requests were changed before being taken; each commit says how.

### New options

`hass_discovery_prefix` (wez#116), `offline_unavailable` and
`disable_platform_mqtt`. See [docs/CONFIG.md](docs/CONFIG.md).

## Fixes

### Startup, login and scenes

| Problem | Upstream |
|---|---|
| Tap-to-Run shortcuts rejected by Govee since early November 2026 | PR wez#739 by UPEngineer (wez#737, wez#745) |
| Startup failure when a device sends translated option names | PR wez#645 by Raul-7-7 (wez#549, wez#565, wez#578) |
| Startup failure on `pactType: -1` | wez#732 |
| All effects lost when a model has no scene list | wez#722 |
| Repeated logins, and possible 24-hour lockout, when the cache cannot be written | PR wez#703 by Nick Greenway (wez#702) |
| Scenes accepted but not applied on some models, such as the H6022 | PR wez#716 by knows-cloud (wez#324, wez#666) |

### Connections and availability

| Problem | Upstream |
|---|---|
| Everything stays `unavailable` after Home Assistant restarts | PR wez#720 by nathang21, PR wez#711 by carloscae (wez#572, wez#227, wez#110) |
| Bridge never reconnects after the MQTT broker goes away | PR wez#730 by PKizzle |
| Bridge hangs forever on an unanswered MQTT connection attempt | PR wez#687 by hartmood (wez#686) |
| Cloud (AWS IoT) control silently stops until a restart | PR wez#723 by paulsmitz1 |

### Devices

| Problem | Upstream |
|---|---|
| Light reports on but is dark at some color temperatures (H60C1) | PR wez#743 by abhishekgovande (wez#742) |
| Segment commands followed by a misleading whole-device update | PR wez#676 by aserper |
| Status sensor says Available for an offline device | PR wez#718 by snoack (wez#551, in part) |
| Air quality monitors H5140 and H5106 have no sensors | PR wez#648 by jj33 (wez#634, wez#561) |
| H605C takes 30-40 seconds to switch | PR wez#751 by TBE4034 |
| H61A9 has no LAN control | PR wez#595 by rutalreja-deloitte (wez#456) |

### New option

The web page's address and port can be set: `http_addr` and `http_port` in the
add-on, `HTTP_ADDR` and `HTTP_PORT` elsewhere (PR wez#697 by fpedrei,
wez#424, wez#200).

## Brought in from govee2mqtt-extended

32 commits by Florian Horner, Paulo Silveira and others. See
[Credits](README.md#credits).

* **Two-factor authentication:** the bridge requests the emailed code and
  accepts it in `govee_2fa_code` (aimed at wez#647, wez#682, wez#627, wez#633)
* **Fewer crashes:** a device missing from state no longer takes down the MQTT
  integration, and an unexpected exit is now reported as a failure (wez#617,
  wez#618)
* **Security:** login details are kept out of logs; vulnerable dependencies
  updated
* **Fans and purifiers:** native `fan` entities
* **Scenes:** next/previous buttons, a scene info sensor, icons and
  descriptions; the active scene stays selected while it animates
* **Effects:** options to disable or filter the list
* **Music:** sensitivity control; multi-colour palettes on H607C, H6020, H60B0
* **LAN:** fewer retries to devices that do not answer
* **Lights without color modes** are no longer dropped (wez#589, PR wez#663)
* **Device work mode** from AWS IoT (PR wez#704)
* **Web page:** status badges and room grouping
* **New model:** H60B0

## Changes you may notice

* The add-on has a new name and slug, so it installs alongside wez's. Run only
  one at a time.
* Entity `unique_id`s are unchanged. New entities are added.
* Sensors that reported `{"value": 6}` now report `6` (wez#369, wez#510).
* The new add-on starts with an empty cache; 2FA accounts may need a new code.
* Some lights offer a **narrower color temperature range**, now taken from
  Govee's data for that device. Check automations that set a very warm or very
  cool value.
* The Status sensor can now read **Offline**.
* If the MQTT broker is unreachable for **5 minutes**, the bridge exits so that
  it can be restarted.
* Scene data is now encoded differently for H6022, H607C, H60B0, H6065, H6066,
  H6052, H6092, H610A, H6079 and H70C4. Only the H6022, H607C and H60B0 changes
  are reported as tried on hardware. If scenes stopped working on one of these,
  please report it.

## Not yet confirmed

* Whether 2FA login works for the reporters of the issues above.
* Whether wez#722's reporter (H6038) gets effects back: the remaining sources
  decide that.
* Recovering a dead AWS IoT connection: only noticing that it died has been
  tested, against a simulated server on Windows. Replacing it has not run
  against Govee or on Linux.
* Air quality monitor and purifier readings (wez#634, wez#667, wez#369).

## Known problems still open

* The very first start still needs Govee to be reachable, and the saved device
  list lasts about a week without a successful fetch (wez#76).
* High CPU use after an MQTT broker restart has been reported (wez#749).
* Many missing device models are not added yet.
* A Home Assistant whose MQTT birth message uses a topic other than
  `<discovery prefix>/status` or `hass/status` is not heard restarting.

## Not in this build

Upstream pull requests wez#724 (scene speed) and wez#698 (H1310 fan), which
need testing on those devices first, and wez#736, for which a smaller fix was
made instead. What is and is not fixed is listed in
[docs/STATUS.md](docs/STATUS.md).

## Not taken from govee2mqtt-extended

Their continuous integration, release tooling, project documents and branding.
The CI setup here borrows their add-on build approach.

## How it was checked

The tests, formatting check and lint pass on Linux. The release workflow runs
them again and publishes nothing if they fail.
