# Testing the pre-release

Thank you for trying it. Very little in this fork has been confirmed on real
Govee hardware, so your report counts. "It works" is useful too.

## Before you start

1. Take a Home Assistant backup.
2. If you are moving from wez's add-on, note how many Govee entities you have,
   then follow
   [the migration steps](README.md#migrating-from-wezgovee2mqtt-zero-entity-loss).
3. Turn on **Start on boot** and **Watchdog** for the new add-on. With Docker,
   keep `restart: unless-stopped`.

## Everyone

- [ ] Your old entities are still there, with the same names and history, and
      none are duplicated.
- [ ] Power, brightness, color and effects work.
- [ ] Restart Home Assistant. Entities become available again within a couple of
      minutes without restarting the add-on.
- [ ] Restart the MQTT broker. Control works again afterwards.
- [ ] Leave it running for a day or more. Control still works.
- [ ] The log has no `panicked`, no `FATAL`, and no repeated logins.

## If this applies to you

| You have | Try | Tell us |
|---|---|---|
| A Govee account with 2FA | [Enter the emailed code](docs/CONFIG.md#two-factor-authentication-2fa) on the web page, then restart a few times | Whether the page asked for it, and whether it asks for a new code again |
| Tap-to-Run shortcuts | Activate one from Home Assistant | Whether they are listed and work |
| H6022, H6065, H6066, H6052, H6092, H610A, H6079 or H70C4 | Choose several effects | Whether the light actually changes |
| H66A1, or a startup failure on wez's version | Start the add-on | Whether it starts |
| A light with color temperature | Set the warmest and coolest values | Whether it stays lit, and whether the range looks right |
| A segmented light | Change individual segments | Whether the app and Home Assistant agree |
| A fan or air purifier | Use the new `fan` entity | Whether speed and modes match the device |
| H5140 or H5106 | Look at the sensors | Whether the values match the Govee app |
| H605C or H61A9 | Switch it on and off | How long it takes |
| An effects list that was empty on wez's version | Open the list | Whether effects appear |
| A device that is unplugged | Check its Status sensor after 20 minutes | What it says |
| Something already using port 8056 | Set `http_port` | Whether the web page loads |

## Newer changes

These are new since the first pre-release. The first one,
`2026.11.26-dd7edbbb`, does not have them.

| You have | Try | Tell us |
|---|---|---|
| Any light on the LAN | `light.turn_on` with `brightness` and a 30 s `transition`, then turn it off halfway | Whether it fades, and stops at once |
| H6061 or H6066 | Change and switch off single panels; switch off the whole room | Whether the right panel changes, and nothing wakes up |
| H1270 | Switch main and halo separately | Whether each works |
| H6006, H600D, H601B, H6039 or H616D | Control it | Whether it responds quickly |
| H5086 plug | Watch the energy sensors over midnight and a replug | Whether totals look right |
| H7170, H7171 or H7173 | Boil, lift off the base, keep warm | Whether the new sensors follow |
| H6098 | Video Mode on and off | What the light does |
| Ice maker or presence sensor | Trigger an event | Whether Home Assistant sees it |
| A switch that showed unknown | Switch it | Whether its state is now right |
| A Govee login configured | Restart the add-on with the internet unplugged, then plug it back in | Whether it starts, and whether live updates return within about 10 minutes |

New in the fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light with colour temperature | Set the warmest and coolest values | Whether the limits and the light look right |
| Any device | Open the web page, choose **Report a problem** | Whether the report loads, shows nothing private, and the GitHub page opens filled in |
| Tap-to-Run shortcuts | Run one | Whether it still works |

New in the ninety-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H1310 or H1370 ceiling fan | With the fan stopped, pick a speed in the Fan Speed select | Whether it starts, and whether Home Assistant shows the fan as on |

New in the ninety-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H1310 or H1370 ceiling fan | With the fan stopped, pick a speed on its new fan entity in Home Assistant | Whether it starts, and at that speed |

New in the ninety-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light with LAN control that comes back on after you switch it off | Switch it off once in Home Assistant, watch the light, and wait half a minute | Whether the light itself went dark, and the lines about it in the log |

New in the ninety-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light with LAN control that does not switch off, with the account sign-in or an API key | Switch it off in Home Assistant and wait 15 seconds | Whether it goes off and stays off, and the lines about it in the log |
| Any plug or light | Switch it with its tile on the web page | Whether you can see at once that it is on or off |
| A light with colour and white | On the web page, pick a colour, then move the White slider | Whether Color follows |

New in the ninety-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A phone or tablet | Open the web page. Scroll with your finger on a slider, then open a light and move its sliders | Whether scrolling leaves the lights alone, whether the sliders still work, and which phone and browser |
| An H6076 with LAN control | Pick a few scenes from Home Assistant, with `prefer_lan_scenes` off | Whether the lamp plays them |
| An H61A2 with LAN control | Set the colour of single segments from Home Assistant | Whether the right part of the rope changes, how long your rope is, and whether you use an API key |
| An H6046, with the account sign-in | Switch Left Bar and Right Bar on and off, from Home Assistant and in the Govee app | Whether the right bar follows, and whether the switches agree with the lamp |
| Any device without power | Wait 16 minutes, then open the web page | Whether it says Missing |

New in the ninety-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light that turns on or off by itself | Look in the log for `not by this bridge` at that time | The line, and what was going on: the TV, a schedule, the Govee app |
| Any light | Switch it from Home Assistant, a group and a Tap-to-Run shortcut | Whether the log wrongly says that it was not this bridge |
| A light with LAN control | Start a slow fade from Home Assistant, and switch the light off in the Govee app halfway | Whether it stays off |

New in the ninety-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6602 sync box, or a light without LAN control, with an API key | With the light off, start an effect from Home Assistant. Then switch it off | Whether the effect is still named a minute later, and whether the light then shows off and stays off |

New in the ninety-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H7145 humidifier, with the Govee account and an API key | Change something in the Govee app | Whether Home Assistant follows within 15 minutes |

New in the ninety-first pre-release. For lights without LAN control, with your
Govee account signed in:

| You have | Try | Tell us |
|---|---|---|
| Any such light | Use it for a day, then open **Report a problem** on the web page | Its model and its `account_answers` |
| One that does not react at times | Turn on **Repeat Missed Commands** and restart | Whether it still misses commands, and any log lines with `did not answer` or `did not follow` |

New in the ninetieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Your own MQTT broker | Stop it, restart the bridge, and start the broker a minute later | Whether the bridge connects within a minute |
| A light on the LAN that sometimes misses a colour | Change its colour a few times, also right after switching it on | Whether it still misses one. The log says `sending it again` when it was repeated |
| An H60A6 with firmware 1.00.48 | Switch it off, and wait a minute | Whether it stays off, and Home Assistant shows it as off |
| An H7038, H702B, H705D or another light with 17 to 32 segments, and your Govee account signed in | A colour for segments 16, 17 and the last one, then a brightness for one of them | Whether only that bulb changes |

New in the eighty-ninth pre-release. All but the H7076 need your Govee account
signed in; for the H7026, H6022 and H612F, LAN control will do as well:

| You have | Try | Tell us |
|---|---|---|
| An H7105 or H7107 tower fan | Oscillation on and off, from Home Assistant and from the Govee app | Whether the fan follows, keeps its swing angle, and the switch follows the app |
| H7026 string lights | A colour for bulb 17 and for bulb 30, then a brightness for one of them | Whether only that bulb changes |
| An H6022 | `Music: Spectrum`, then `Music: Rolling` | Whether the lamp stays lit, and whether each is the one that the Govee app calls by that name |
| An H612F | Each `Music:` effect | Whether the strip reacts to sound |
| An H7076 | Segments 1 to 4 | Which part of the light each one is, and whether any part is missing |
| An H7124 | The display light switch | Whether the display goes dark and comes back |

New in the eighty-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| The standalone Docker image | Run `docker ps` a few minutes after the start, then stop your MQTT broker for two minutes | Whether it says `healthy`, then `unhealthy`, then `healthy` again |

New in the eighty-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| A device with switches besides Power Switch, such as a fan's oscillation | Switch one on and off in Home Assistant, then in the Govee app or on the device | Whether the switch stays where you put it, and follows a change made elsewhere |
| A light that shows "off" while it is on | Check your automations, turn on **Show Unknown States** and restart | Whether it now shows two buttons, and whether they work |

New in the eighty-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light whose brightness in Home Assistant differs from the Govee app | Set 100%, 50% and 10% in Home Assistant, and wait a minute after each | What Home Assistant and the Govee app show each time |
| A light that sometimes ignores a command | Use it for a day, then choose **Report a problem** on the web page | The `commands` part of the report for that light, and the log lines that say "was told" |
| A purifier, humidifier or other device with **Mode/Scene** | Choose a scene there, then switch the device off | Whether Mode/Scene goes empty, and still works when you choose a scene again |
| An H6159 | Switch it, dim it and change its colour with LAN Control off | Whether it follows, and which API the log says was used |

New in the eighty-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H1310 or H1370 ceiling fan, with your Govee account signed in | Switch the fan and each light from Home Assistant and from the remote, and set the Fan Speed | Whether every switch and the speed stay right, and whether the light stays off when only the fan changes |
| An H7129 air purifier, with your Govee account signed in | Switch the nightlight, change the mode on the unit, and watch PM2.5 | Whether Home Assistant follows within a few seconds |

New in the eighty-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light with segment entities | Set all its segments to one colour and brightness at once, then to a few different colours | How long it takes, and whether any stays off or gets the wrong colour |
| An H6054 | Set 100%, 50% and 10% in Home Assistant, then the same in the Govee app | Whether the light follows, and whether both show the same number |
| An H6117 | The same, and wait a minute after each | What Home Assistant shows each time |

New in the eighty-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6079 Floor Lamp Pro with LAN Control on | Dim a segment, change a few of segments 10 to 14 (the base), and switch some off and on again | Whether the right segments change at once, and whether Home Assistant flickers |

New in the eighty-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H619A or H619C strip on the LAN | From off, set only a low brightness; from off again, start a fade | Whether it still flashes brighter first |

New in the eightieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Govee account signed in, with or without two-step verification | Update from the previous version and restart | Whether you stay signed in, or are asked for your sign-in or a code again |

New in the seventy-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H619A, H619C or H61C3 strip on the LAN | With the strip off, start a scene together with a low brightness; then, from off again, set only a low brightness | Whether it flashes brighter first, whether Home Assistant shows it as on, and whether an H61C3 takes several seconds to start |

New in the seventy-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light on the LAN that plays scenes | Set `extra_scene_models` to `H608B`, restart, and pick a few effects that end in `(H608B)` | Your light's model, and which of them play, look different or do nothing |

New in the seventy-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6079 Floor Lamp Pro and a Govee account login | Switch its 14 segments off quickly, one after another, and wait about 15 seconds | Whether all of them end up off, and whether the log says "reports that it missed a command" |

New in the seventy-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6054 and a Govee account login | Set brightness to 100%, 50% and 10% in Home Assistant | Whether the slider stays where you put it, and whether the light matches what the Govee app shows |
| An H60B0 on the LAN, with LAN scenes on | Pick White Light, then Ocean, Nebula or Saturn | Whether the ripple light moves, and whether any scene looks wrong |
| An H6079 Floor Lamp Pro | Turn on only the base, then turn on one of segments 1 to 9; turn the lamp off and turn a segment on | Whether segments 1 to 9 show as off at first, and whether the pillar, and then the lamp, comes on |

New in the seventy-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6079 Floor Lamp Pro | Switch a segment off in Home Assistant, then switch the lamp off and on | Whether the segment stays off, whether there are 14 segments, and whether they show as off while the lamp is off |

New in the seventy-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6079 Floor Lamp Pro | Change a segment's colour in the Govee app, then switch it off and on from Home Assistant | Whether the segment light follows the app, whether Off darkens the segment, and what On does to a dark one |

New in the seventy-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H7145 humidifier, with the Govee account signed in | Let the tank run dry, then refill it, with the humidifier on and with it off | Whether Tank Empty turns on, then off, and how long each took |

New in the seventy-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6079 Floor Lamp Pro | Switch the base and the pillar light off and on in the Govee app, and from Home Assistant | Whether the two switches in Home Assistant follow within a few seconds, and whether any ends up wrong |

New in the seventy-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H16B0 | Enable Segment 1 and switch it on in red | Whether the top of the bar lights, not the bottom |

New in the seventieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6871, or any LAN light, with Prefer LAN Scenes or LAN Scenes Only on | Pick Sunrise, then other scenes | Whether Sunrise plays, how fast, and whether any scene plays wrongly over the LAN |
| An automation that waits for a scene | Subscribe to `gv2mqtt/<id>/scene-applied` and pick a scene | Whether `lan` or `platform` arrives, and when |
| Cloud-only bulbs that Govee still lists but the account can no longer write to | Restart, then watch the log for "IoT disconnected" | Whether it drops once and names the bulb, and whether the other bulbs have a state within a minute |
| An H60B0 | Set the Ripple Flow Rate number | Whether the Ripple Light speeds up and slows down |
| An H16B0 | Enable a Segment light, and pick the Vibrant effect | Which segment lights up, and how the colours lie along the lamp |

New in the sixty-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A LAN light on a wall switch, with Unavailable When LAN Stops Answering off | Cut its power while the bridge runs and wait 16 minutes | Whether its Status sensor changes to Missing, and whether it goes back to Available when the power returns |

New in the sixty-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6099 with your Govee account signed in | While the TV shows something, pick each of the four Screen Sync choices | Whether the backlight changes to match each (Game fast, Movie slow, Part follows each edge, All one colour), and the log line "Using IoT API to set ... screen sync" |

New in the sixty-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light with segments that you control through Govee's cloud (an API key, no LAN segment control), such as an H60A1 | Switch all its segments on to one colour, then to several different colours, then one segment alone | Whether they come on together or in a few steps, whether any stayed off or took the wrong colour, and the log lines "Using Platform API to set ... segments [...]" |

New in the sixty-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light with segments that answers on the LAN, other than an H60A1 (which was tried and does not react) | Put the model in Segments Over the LAN, restart, then set several segments to different colours and brightness | Whether the segments react, how fast, and whether the log says "Using LAN API to set" |

New in the sixty-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light on the LAN and an API key | Switch on Prefer LAN Scenes, restart, then pick several scenes | Whether they apply faster, and whether any scene plays differently from before |
| A light that sometimes fails its cloud poll | Watch the log for "requesting update via Platform API" | Whether it repeats every 30 seconds (it should now wait five minutes) |

New in the sixty-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H16B0 on the LAN | Set the Bar and the Upper Ring to different colours, then switch Gradient Toggle off and on | Whether the top of the Bar takes the Bar's colour with it off and the ring's with it on |

New in the sixty-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H60B0 with its part lights enabled | Switch two of its lights on, then the third | Whether the light that goes off on the lamp is the one Home Assistant shows off |

New in the sixty-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H60B0 with its part lights enabled | Set a white (colour temperature) on the whole lamp | Whether the Lower Light shows on and the Ripple and Side lights show off, as the lamp does |
| An H706 strip or an H2800 | Set colour, brightness and white on a group or zone, and play a few scenes | Whether anything differs from before; nothing should |

New in the sixty-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H6052 lamp, with or without a LAN Control switch | Switch it on and off, then change brightness and colour, from Home Assistant | Whether the lamp follows each command, and whether Home Assistant shows the change |

New in the sixtieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A lamp with a slow or weak Wi-Fi link | Fade it with a transition of 10 seconds, several times | Whether every fade runs to the end, and whether the add-on log shows "did not confirm" |

New in the fifty-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H16B0, H60B0 or H7025 on the LAN | Enable the "(experimental)" lights and try colour, white, brightness, off and on for each | Which part or bulb reacted, anything that reacted which should not have, and anything that stayed dark |

New in the fifty-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light with effects, with LAN control or a Govee account | Pick an effect, then set Effect Speed to 100, to 0 and back to 50 | Whether the speed changes, whether 50 looks like the effect as you picked it, and any effect that breaks or leaves the lamp dark |

New in the fifty-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H5059 leak sensor | Wet its probes, wait, then dry them | Whether Moisture turns to wet and then to dry, and how long each takes |

New in the fifty-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Govee group | Turn it off in Home Assistant | Whether every lamp goes dark |
| A Govee group | Pick a warm white and a brightness, then close and reopen the light | Whether they are still shown |

New in the fifty-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Govee group | Set a warm white, then a cool white | Whether the lights follow |
| An H5059 leak sensor | Wet its probes, then dry them | What the Leak event shows each time, if anything |
| A Govee gateway | Look for it among the MQTT devices | Whether anything you used is gone |

New in the fifty-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light on your network (LAN) | In Home Assistant, pick an effect | Whether the effect's name shows at once |
| Several lights on your network | Switch them all off and on together a few times | Whether any lamp is left behind |
| A light on your network | Turn it on with a 30 second transition | How long the fade takes |
| An H16B0, or an H60B0 without an API key | Try several effects | Which ones play |

New in the fifty-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light with white temperature, and the web page | Move the White slider from one end to the other | Whether the light follows, and whether white looks brighter than white from the colour picker |
| Any light with effects, and the web page | Pick an effect, then None | Whether the effect stops |

New in the fifty-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light with effects | Pick an effect, then pick None at the top of the list | Whether the effect stops, and which colour the light goes to |

New in the fifty-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| A DreamView group and an API key | Open the group's effect list, and pick a few effects | Whether the list matches the Govee app, and whether each effect starts |

New in the fiftieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light and a Govee account login | Change its power and colour from Home Assistant and from the Govee app, as you normally would | Whether Home Assistant ever jumps back to an earlier power state or colour |

New in the forty-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 on the LAN | Start a music effect, switch the light off, set Music Sensitivity, then wait a quarter of an hour | Whether the value stays as you set it, and the light shows no effect while off |

New in the forty-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H6054 and a Govee account login | Set a colour, then a colour temperature, then the brightness | Whether each one changes the light, and whether it still switches on and off |

New in the forty-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| H7180 rice cooker and a Govee account login | Start a program from the Govee app | Whether **Program** and **Set Temperature** match the cooker |

New in the forty-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Tap-to-Run shortcut that starts a DreamView, a Govee account login and an API key | Run it from Home Assistant | Whether the DreamView starts, with the right effect |
| H605C and a Govee account login | Turn **Video Mode** on, then off | Whether camera sync starts, and what the backlight shows after off |

New in the forty-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 over the local network | Restart the add-on while music plays | Whether Music Sensitivity shows a number |
| H2800 over the local network | While a music style plays, change the desk light | Whether the style comes back |
| H2800 over the local network | Change the desk's colour temperature in the Govee app | Whether Home Assistant shows the new value |
| H2800 over the local network | Restart the add-on while a scene plays | Whether the Gradient Toggle shows on or off |

New in the forty-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 over the local network | While a music style plays, move the Music Sensitivity slider | Whether the lamp responds at once |
| A light with music styles and a Govee account login | Pick a style in the Govee app | Your model, and whether Home Assistant shows the right style |
| H6601, H605C or H7055 | Pick a `Music:` effect in Home Assistant | Whether the lamp switches |

New in the forty-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light whose scenes have -A and -B variants | Open its effect list, and run any automation that names the plain scene | Whether a name you used has gone, and whether the automation still plays it |

New in the forty-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 over the local network | Pick a scene from Home Assistant, then power-cycle the lamp | How long the scene took to show, and whether Home Assistant still shows its name after the power cycle |
| Another light with the local network turned on | Pick a scene whose name ends in -A or -B | Whether it shows |

New in the forty-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 over the local network | Play a scene, then change the desk light's brightness or colour temperature | Whether the scene starts again about a second later, and whether switching the lamp off straight after leaves it off |

New in the fortieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 reached over the local network | Change the colour, brightness and on/off of Ambient, Wall and Desk from Home Assistant, then change them in the Govee app | Whether the lamp and Home Assistant agree, and whether your old zone switches and segment lights still work |
| A group made in the Govee app | Switch it on from its light, then off again from the same toggle | Whether "off" works |

New in the thirty-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A group made in the Govee app | Turn it on from its light in Home Assistant, then use the light's toggle, and the tile on the web page | Whether "off" now works from both. If not, use Report a problem on the web page |

New in the thirty-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H6054 | Start a music effect, then turn on the "Video Mode" switch | Whether the bars go back to following the screen |
| H2800 | Use it as before | Whether anything changed. Nothing should; this is groundwork |

New in the thirty-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 | Under the device's configuration, change Power-Off Memory, Ambient Brightness Preference and Motion Distance, then check the Govee app | Whether the lamp and app agree, and whether a schedule you saved in the app (button indicator, motion) is still there |
| Any light, with the account sign-in | Change it in the Govee app and in Home Assistant, in turn | Whether Home Assistant always shows the newest on/off and brightness |

New in the thirty-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Tap-to-Run shortcuts in the Govee app, with the account sign-in | Run a shortcut from Home Assistant, then run the same one again a few minutes later | Whether it works every time, not just the first. If not, use Report a problem on the web page |

New in the thirty-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A sync box (H6604) with an API key | Pick each HDMI input from the new `HDMI Input` dropdown | Whether the box changes input, and whether the dropdown follows when you change it on the box. If not, use Report a problem on the web page |
| H7171 kettle | Look at the log after a few minutes | Whether the decoding error that came about once a minute is gone |
| H6054 | Set brightness to 50% and 100% in Home Assistant | Whether the slider shows what you set |
| H7073 with the account sign-in | Change the colour in Home Assistant | Whether the lamp follows |

New in the thirty-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light with its Status sensor shown in Home Assistant | After a day, look at the database size under Settings, System, Storage, or at the sensor's history | Whether the Status sensor still adds many rows |
| H1270 | Switch main and halo on and off from Home Assistant | Whether each switch stays where you put it |

New in the thirty-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light | On the bridge's web page, click the tile beside its name, then click it again | Whether the light switches, whether the tile changes at once, and whether the power switch beside it agrees |

New in the thirty-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| Bluetooth-only devices, or a group made in the Govee app | Open the bridge's web page | Whether each is labelled, and has no controls that cannot work |
| A light set to a colour temperature | Look at its tile on the web page | Whether the tile is white, as in Home Assistant, not an old colour |

New in the thirty-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Govee API key and a group made in the Govee app (DreamView or group control) | Restart the bridge | Whether the group appears in Home Assistant, and whether its scenes are listed |

New in the thirtieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 with LAN control and no Govee API key | Choose several scenes in Home Assistant, including Siren | Whether each looks as it does in the Govee app |
| H2800 with a Govee account login | With the phone's Bluetooth off, pick Sunrise in the Govee app | Whether **Scene Info** in Home Assistant names it |

New in the twenty-ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Govee account with 2FA, on the Home Assistant add-on | When Govee asks for a code, enter it through the **Govee** panel in the sidebar | Whether the form loads and accepts the code there, and your devices appear afterwards |
| A Govee account login and a light with scenes | With the phone's Bluetooth off, pick a scene in the Govee app | Your model, and whether **Scene Info** in Home Assistant names the scene |

New in the twenty-eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H607C, H60B0 or H60B2 with LAN control | Run a music mode, switch the lamp off, then turn it on with a color | Whether it comes on in that color, and the same with a color temperature |

New in the twenty-seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| H6104 with account login | Set red, then green, with the strip on; then turn it off and pick a color | What the strip does each time |

New in the twenty-sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H1250 with account login | Switch the main light and the ring separately, then switch the ring in the Govee app | Whether the lamp does it, and whether Home Assistant follows |

New in the twenty-fifth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H2800 monitor light bar | Switch each zone and gradient, and set single segments | Whether the bar does it, and whether Home Assistant matches, also after changes in the Govee app |

New in the twenty-fourth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H6104 with account login | Set red, then green, then a warm white; also pick a color while the strip is off | What the strip does each time |

New in the twenty-third pre-release:

| You have | Try | Tell us |
|---|---|---|
| A LAN light you can remove and add again in the Govee app | Remove it, restart the bridge, add it again, and wait about 25 minutes | Whether its name and effects appear without a restart |

New in the twenty-second pre-release:

| You have | Try | Tell us |
|---|---|---|
| H6104 with account login | Change the brightness in the Govee app or by voice | Whether Home Assistant shows the same value, at once and 15 minutes later |

New in the twenty-first pre-release:

| You have | Try | Tell us |
|---|---|---|
| H6104 | Set 1%, 50% and 100% brightness from Home Assistant, and wait a minute after each | Whether Home Assistant shows the value you set |

New in the twentieth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H706A, H706B or H706C with LAN control | Color the first and last segment, then try `set-pixels` and `set-group-white` | Whether the right lights change, and whether the number of segments is right |
| A cloud-only device | Switch it on and off from Home Assistant | Whether the switch stays where you put it |
| A LAN light on a wall switch | Turn on **Unavailable When LAN Stops Answering**, cut its power for three minutes, restore it | Whether it shows unavailable, and how long it takes to come back |
| H60A6 | Set the warmest and coolest white | Whether Home Assistant updates at once |

New in the nineteenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A color light | Open the web page from Home Assistant and pick a strong color (reload with Ctrl+F5 first) | Whether the light and Home Assistant follow |

New in the eighteenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light | Drag the brightness slider on the web page, once with the light on and once with it off | Whether the light and Home Assistant follow |
| A light with effects | Choose an effect on the web page | Whether it starts, and whether Home Assistant shows it |

New in the seventeenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| The web page | Look at your devices, switch one from the page, then switch it in Home Assistant | Whether the icons, status and switches are right |
| A sensor, plug, kettle or humidifier | Find it on the web page | Whether a control you used is missing |

New in the sixteenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| An H61E5 | Colour segment 1, then segment 12 | Whether each changes the matching segment in the Govee app |
| An H7025, with [music palettes](docs/MUSIC_MODE.md) turned on | Send one palette per style | Which styles react to sound, and any that switch the light off or hang it |

New in the fifteenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light shown with the wrong number of segments | Set `segment_counts`, such as `H612D=20`, restart, then colour the first and last segment | Whether each changes the right part, and any error in the log |
| A Govee account and an API key, and a log that says AWS IoT disconnected | Control a light that has no LAN control while it is disconnected | Whether the command works |

New in the fourteenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| Any light on the LAN | Change brightness and colour temperature several times in a row | Whether each takes effect promptly, and the value shown is right |
| H6004, H6008, H6009 or H612B and a Govee account | Control it | Whether it responds quickly, and the white range looks right |
| A snapshot with the same name as a scene | Choose that name | Whether the scene is applied |
| A Govee account | Restart the MQTT broker | Whether the log shows a new AWS IoT connection |

New in the thirteenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| H60B2 | With `music_palette` on, send Bloom, Rhythm and Stippling [palettes](docs/MUSIC_MODE.md). Reported working on one lamp | Whether all three sections show your colours and react to sound |

New in the twelfth pre-release. These need a setup **without** a Govee API key:

| You have | Try | Tell us |
|---|---|---|
| H607C or H60B0 | Choose several effects, then the same names in the Govee app | Which you chose, and whether the two look the same |
| H6020 | Nothing for now: effects are known not to work without an API key | |

New in the eleventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| The add-on | **Open web UI**, then change your Home Assistant theme or dark mode | Whether the page matches, and changes with it |

New in the tenth pre-release:

| You have | Try | Tell us |
|---|---|---|
| The web page | Choose each **Theme**, then reload | Whether the choice is kept and everything is readable |

New in the ninth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A Govee account with 2FA | Press **Purge Caches**, then restart the add-on | Whether it starts without asking for a code |
| H6020, H607C, H60B0, H60B2, H7025 or H8057 | Set the warmest and coolest white | Whether it stays lit, and whether the range looks right |

New in the eighth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light on the LAN | Switch it off at the wall, restart the add-on, wait a minute, restart Home Assistant, then switch the light back on | Whether it becomes available within a couple of minutes |

New in the seventh pre-release:

| You have | Try | Tell us |
|---|---|---|
| The add-on | Choose **Open web UI** | Whether your devices are listed and can be switched |
| The add-on | In that page, choose **Report a problem** and download the report | Whether the file downloads |
| A device or group to hide | Add it to `ignore_devices`, restart, delete it under the MQTT integration | Whether it stays gone after another restart |

New in the sixth pre-release:

| You have | Try | Tell us |
|---|---|---|
| A light that shows commands as sent but does not react | Add its model to `no_iot_control` (needs the API key) | Whether it now responds |
| A heater with Auto Stop | Turn on the **Auto Stop** switch, set the target temperature | Whether the Govee app shows Auto Stop on |
| H61C3 | While it is off, turn it on with a brightness | Whether it lights up |
| H604A | Switch it on and off many times | Whether any command is lost |
| H600A, H61E6 or H713C | Use it | Whether the controls and readings work |
| A battery sensor and a Govee account | Compare the **Battery** sensor with the app | Whether they match, and whether it changes over days |
| A broker with TLS | Set `mqtt_tls` or `mqtt_ca`, with host and port | Whether it connects |

## Reporting

From the fourth pre-release, the web page's **Report a problem**
does most of this for you. Otherwise open an
[issue](https://github.com/fleshinachair/govee2mqtt-revived/issues) with:

* The device model, such as `H6159`
* The version from the add-on's **Info** tab
* Add-on or Docker
* What you did, what you expected, what happened
* The log, from startup if you can

**Check the log for personal details before posting it.** For more detail set
`debug_level` to `govee=trace`, but trace logs can contain passwords and tokens.

## Going back

Stop the new add-on and start the old one. With Docker, restore the old image
name and run `docker compose up -d`.
