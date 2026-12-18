<div align="center">

# Hushwave

**Real-time microphone noise cancellation for Windows.**
No AI model, no cloud, no account. Just fast, careful signal processing.

![License: MIT](https://img.shields.io/badge/license-MIT-orange)
![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-blue)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-b7410e)
![Classic DSP, no AI](https://img.shields.io/badge/engine-classic%20DSP%2C%20no%20AI-success)
![English and Persian](https://img.shields.io/badge/UI-English%20%7C%20%D9%81%D8%A7%D8%B1%D8%B3%DB%8C-informational)
[![Special thanks: agentrouter.org](https://img.shields.io/badge/special%20thanks-agentrouter.org-blueviolet)](https://agentrouter.org)

[**Download**](../../releases/latest) · [Features](#features) · [Use it in Discord, Zoom and Teams](#use-it-in-discord-zoom-teams-and-teamspeak) · [Build from source](#build-from-source) · [فارسی](#فارسی)

<img src="docs/images/main-en.png" alt="Hushwave main window" width="760">

</div>

---

> **Special thanks to [agentrouter.org](https://agentrouter.org)** for giving us the AI access and the credits
> that made this project possible. Without their support Hushwave would not exist. Thank you!

Hushwave cleans your microphone before other people hear it: fans, air
conditioners, keyboard clicks, mains hum, room echo and even the people talking
behind you. It sits between your microphone and your call app, uses about 1 % of
one CPU core for the signal processing and adds **12.5 ms** of delay.

Everything runs on your PC. There is no model to download, no GPU needed and
nothing is sent anywhere.

## Features

| | |
|---|---|
| **Noise removal** | Steady noise (fans, air conditioners), mains hum, keyboard and mouse clicks. Three strengths: Light, Balanced, Max. |
| **Echo removal** | Measures your room and removes the reverb that makes calls sound hollow. |
| **Background voices** | Quiets other people talking behind you (by loudness; off by default). |
| **Auto volume** | Keeps your voice at an even level. Noise is never boosted. |
| **Voice tone** | Natural, Warm or Clear. |
| **Microphone test** | Record 10 seconds and play *Before* and *After* to hear the difference. |
| **Listen to yourself** | Hear your cleaned voice in your headphones while you talk. |
| **Mute key** | One global key mutes you in every app, or switch to push-to-talk. A small sign at the top of the screen shows when you are muted. |
| **Settings per app** | For example *Max* while a game is in front, *Balanced* in Zoom. Switches by itself. |
| **First-start guide** | Three steps: pick your microphone, set up the virtual microphone, choose it in Discord or Zoom. |
| **English and فارسی** | The app and the installer, fully mirrored from right to left in Persian. |
| **Light on resources** | Tray icon, starts with Windows, reconnects when you unplug and replug the microphone, recovers from crashes by itself. |

## Screenshots

| | |
|---|---|
| <img src="docs/images/mic-test.png" alt="Microphone test"> | <img src="docs/images/settings-apps.png" alt="Settings per app"> |
| **Microphone test:** hear *Before* and *After* | **Settings per app:** each program gets its own strength |
| <img src="docs/images/settings-keys.png" alt="Mute key and push-to-talk"> | <img src="docs/images/guide.png" alt="First-start guide"> |
| **Mute key** or push-to-talk | **First-start guide** for Discord, Zoom, TeamSpeak and Teams |
| <img src="docs/images/main-fa.png" alt="Persian main window"> | <img src="docs/images/settings-fa.png" alt="Persian settings"> |
| **Persian**, right to left | **Persian** settings |

<details>
<summary>The installer (English and Persian)</summary>

| | |
|---|---|
| <img src="docs/images/installer-en.png" alt="Installer in English"> | <img src="docs/images/installer-fa.png" alt="Installer in Persian"> |

</details>

## Download

Get both files from the **[Releases page](../../releases/latest)**:

| File | For |
|---|---|
| `Hushwave-Setup-<version>.exe` | A normal installation: shortcuts, start with Windows, clean removal from *Settings > Apps*. |
| `Hushwave-<version>-portable.zip` | No installation. Unzip anywhere and run `hushwave.exe`. Settings stay in the `data` folder next to it. |

Both contain the same program. `SHA256SUMS.txt` lets you check your download.

> **Windows may warn about an unknown publisher.** The files are not
> code-signed yet. Choose *More info > Run anyway*, or check the checksum first.

## Use it in Discord, Zoom, Teams and TeamSpeak

Other apps need a *microphone* to receive your cleaned voice. Hushwave sends its
output to a virtual microphone, and you choose that microphone in your app.

1. Install the free virtual cable **[VB-CABLE](https://vb-audio.com/Cable/)** and restart Windows.
2. Start Hushwave. It finds the cable by itself.
3. *(Optional)* In *Settings > Sound* press **Name it "Hushwave Mic"**. Windows asks for permission once.
4. In your app, choose that microphone:
   - **Discord:** Settings, Voice & Video, Input Device
   - **Zoom:** Settings, Audio, Microphone
   - **Teams:** Settings, Devices, Microphone
   - **TeamSpeak:** Tools, Options, Capture, Capture Device

   Turn off the app's own noise suppression so the two do not fight.

The first-start guide in Hushwave shows the same steps.

### Hushwave's own virtual microphone driver

The repository contains a complete kernel driver, **Hushwave Mic**
(`driver/`), derived from Microsoft's Simple Audio Sample. It builds, passes its
ring-buffer tests and the Windows driver checks (`infverif`), but **it has not
been loaded on a real PC yet**: Windows loads such a driver only when Microsoft
has signed it, or when Secure Boot is off and test mode is on. Until it is
signed, the installer installs the app without the driver and uses a virtual
cable as described above. Details: [docs/signing.md](docs/signing.md).

## How it works

```
 microphone ─► Hushwave engine ─► virtual microphone ─► Discord / Zoom / Teams
 (WASAPI)      · low-delay STFT      (VB-CABLE, or the
               · hum, click and        Hushwave Mic driver)
                 steady-noise removal
               · echo and background
                 voice removal
               · voice tone, auto
                 volume, gate
```

- **Low-delay processing:** an asymmetric STFT (960-sample window, 480 hop, 120 synthesis overlap) gives **12.5 ms** of algorithmic delay instead of the usual 20 ms.
- **Real-time safe:** the audio threads never allocate, lock or log.
- **Tiny dependencies:** only `windows`, `slint`, `serde`/`toml` and `log`. The FFT, resampler and all filters are written in this repository.
- **Tuned by measurement:** `hushwave-bench --quality` and `--talkers` score every filter change.

Measured on an Intel Core i5-12400F, Windows 11, 100 % display scaling:

| | |
|---|---|
| Signal processing | about 1 % of one core, 12.5 ms delay |
| Whole app, window open | 1 % of the CPU, 34–36 MB of memory |
| In the tray | 0.02 % of the CPU, 28 MB of memory |

## Build from source

You need Windows 10 or 11 (64-bit), [Rust](https://rustup.rs), and for the
installer the .NET SDK. The driver also needs Visual Studio and the Windows
Driver Kit; `tools\setup-dev.ps1` sets up Visual Studio, the driver kit and Rust.

```powershell
git clone https://github.com/PunisherCCC/hushwave.git
cd hushwave

cargo test --release                      # 205 tests
cargo build --release                     # target\release\hushwave.exe

tools\build-release.ps1                   # release\Installer and release\Portable
```

Run it without the driver and hear the result on your speakers (use headphones):

```powershell
$env:HUSHWAVE_CONFIG = "$env:TEMP\hushwave\config.toml"
target\release\hushwave.exe --listen
```

### Repository layout

| Folder | Contents |
|---|---|
| `engine/` | Audio engine: WASAPI capture and render, DSP, ring buffer, command-line tools, benchmark |
| `app/` | The desktop app `hushwave.exe` (Slint UI, tray, hotkeys, settings, crash recovery) |
| `setup/` | The themed installer and uninstaller |
| `installer/` | WiX v5 MSI that the installer wraps |
| `driver/` | C++ virtual microphone driver (PortCls WaveRT) |
| `model/`, `training/` | Optional neural network code. Not used by default: classic DSP is the product's default path. |
| `tools/` | Setup, build, signing and verification scripts |
| `docs/` | Design notes, measurements and guides |

More: [classic DSP](docs/classic-dsp.md) · [new features](docs/features.md) · [installer and portable version](docs/release.md) · [app](docs/phase5.md) · [installer, crash recovery, logging](docs/phase6.md) · [driver](docs/phase2.md) · [signing](docs/signing.md) · [original specification](docs/spec.md)

## Known limits

- Windows only. The installer and the app speak English and Persian.
- The downloads and the driver are not code-signed yet.
- Background-voice removal works by loudness: it quiets people who are quieter than you, not people who are louder.
- Sending to a real VB-CABLE and the *Name it "Hushwave Mic"* button were written and unit-tested, but not yet tried against a real cable.

## License

[MIT](LICENSE) for the code in this repository. The driver in `driver/` is
derived from Microsoft's Simple Audio Sample and keeps its
[Microsoft Public License](driver/LICENSE-MS-PL.txt). The app is built with
[Slint](https://slint.dev), which has its own license terms: read them before
you redistribute your own builds. `tools\third-party-notices.ps1` lists every
dependency with its license.

## Special thanks

**[agentrouter.org](https://agentrouter.org)** gave us the AI access and the credits to create this
project. Hushwave was designed, written, tested and documented with that help. Thank you for believing in it and
making it possible.

---

<div dir="rtl" align="right">

## فارسی

**هاش‌ویو** نویز میکروفون را در لحظه حذف می‌کند: صدای فن و کولر، کلیک‌های کیبورد، وزوز برق، اکوی اتاق و حتی صحبت اطرافیان. بدون هوش مصنوعی، بدون اینترنت و بدون ثبت‌نام اجرا می‌شود و همه‌چیز فقط روی کامپیوتر خودتان انجام می‌شود.

- برنامه و نصب‌کننده هر دو **فارسی و راست‌به‌چپ** هستند.
- **آزمایش میکروفون:** ۱۰ ثانیه ضبط کنید و صدای «قبل» و «بعد» را بشنوید.
- **کلید بی‌صدا** برای همه برنامه‌ها، یا حالت «نگه‌دار و صحبت کن».
- **تنظیم جدا برای هر برنامه**، مثلاً «حداکثر» در بازی و «متعادل» در زوم.
- **راهنمای شروع** در سه قدم: میکروفون را انتخاب کنید، میکروفون مجازی را راه بیندازید و آن را در دیسکورد یا زوم انتخاب کنید.

**سپاس ویژه** از [agentrouter.org](https://agentrouter.org) که با فراهم کردن دسترسی به هوش مصنوعی و اعتبار، ساخت این پروژه را ممکن کرد.

برای استفاده در دیسکورد، زوم و تیمز ابتدا کابل مجازی رایگان [VB-CABLE](https://vb-audio.com/Cable/) را نصب کنید. برنامه خودش آن را پیدا می‌کند. فایل نصب را از [صفحه Releases](../../releases/latest) بگیرید.

</div>
