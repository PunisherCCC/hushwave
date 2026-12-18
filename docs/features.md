# Features added in 0.2.0

| Feature | Where in the app | Code |
|---|---|---|
| Microphone test: record up to 10 s, play "Before" and "After" | **Test microphone** on the main page | `engine/src/recorder.rs`, `engine/src/win/playback.rs` |
| English and Persian, mirrored from right to left | Settings > General; first page of the guide; the installer | `app/src/text.rs`, `S` and `Row` in `app/ui/controls.slint` |
| Mute key (Ctrl+Alt+K), or push-to-talk | Settings > Keys and mute; **Mute** button; tray | `app/src/hotkey.rs`, `Controls::set_muted` |
| Sign at the top of the screen while muted or talking | Settings > Keys and mute | `app/src/sign.rs` |
| First-start guide: microphone, virtual microphone, choosing it in Discord, Zoom, TeamSpeak and Teams | First start; Settings > General | `app/ui/app.slint`, page 2 |
| Listen to yourself | Microphone test; Settings > Sound | `LiveEngine::set_listening` |
| Voice tone: Natural, Warm, Clear | Settings > Sound | `engine/src/dsp/tone.rs` |
| Noise reduction per app | Settings > Apps | `app/src/apps.rs` |
| Virtual cable shown as "Hushwave Mic" | Settings > Sound; guide, step 2 | `engine/src/win/rename.rs` |

## How they behave

- **Microphone test** works without a virtual microphone: the engine then runs
  with no output (`OutputTarget::Nothing`, state `Preview`). The recording
  stays in memory and is never saved.
- **Mute** fades out within one 10 ms frame. It is not remembered: the app
  starts unmuted, except with "Hold to talk", where it starts muted. The
  release of the push-to-talk key is polled every 15 ms, only while it is held.
- **The sign** lets clicks through and never takes the focus. A game in
  exclusive full screen hides it.
- **Per app:** the program in front is checked once a second, only if there are
  rules (at most 6). The setting on the main page itself does not change.
- **Listening** uses a second output with its own ring, so it cannot disturb
  what other apps hear. It is off after a restart.
- **Persian:** every text stands next to its English one (`S.t(en, fa)` in
  .slint, `t(en, fa)` in Rust). "As Windows" follows Windows' display language.
  The wave stays left to right. Windows Installer's own error messages and log
  files are not translated.

## "Hushwave Mic" in Discord

Windows only loads our own driver with Microsoft's signature, or with Secure
Boot off and test mode on (see [signing.md](signing.md)). Until then:

1. Install VB-CABLE (vb-audio.com) and restart Windows.
2. In Hushwave: Settings > Sound > **Name it "Hushwave Mic"**. Windows asks for
   permission, because names of devices belong to the whole PC
   (`hushwave.exe --name-cable`).
3. In Discord: User Settings > Voice & Video > Input Device > **Hushwave Mic
   (VB-Audio Virtual Cable)**. Turn off Discord's own noise suppression.

## Tested on 2026-12-17 (Windows 11, live USB microphone)

Recording and both playbacks, mute by key, push-to-talk, the sign, the rule of
the program in front, adding a rule, listening, every page in both languages,
opening the installer in both languages. CPU: 1.1 % while listening with the
window open, 0.02 % in the tray without sound. Memory: 34 to 36 MB with the
window open, up to 39 MB during the microphone test (the spec asks for 35),
28 MB in the tray.

Not tested: renaming and feeding a real VB-CABLE (none is installed here), the
sign over a full-screen game, the sound of the voice tones by ear, and a full
installation of 0.2.0 (0.1.0 was installed and removed; since then only the
installer's texts and its language setting changed).
