# Release: installer and portable version

```powershell
tools\build-all.ps1      # driver, all tests
tools\build-release.ps1  # both downloads
```

| Folder | Contents |
|---|---|
| `release\Installer` | `Hushwave-Setup-<version>.exe`: one file, nothing else needed |
| `release\Portable` | `Hushwave\` ready to run, and the same as a `.zip` |

Both contain the same `hushwave.exe`.

## Installer

The `setup` crate: a window in the app's style (Slint, controls shared through
`app/ui/controls.slint`) around the MSI from `installer/`. Windows Installer
does the work, so updates, rollback and removal are transactional.

- **Look:** the app's theme and its glowing wave (`app/src/visual.rs`).
- **Window:** install (folder, desktop shortcut, start with Windows), progress,
  done; "already installed" offers reinstall / update / uninstall. The marks
  around the dial show the progress and the noise dies away with it; with
  Windows' animation effects off the wave stands still.
- **Language:** English or Persian, as Windows, with a button to switch; the
  choice is passed to the app (`hushwave.exe --set-language`).
- **Uninstall:** `Uninstall.exe` (opened from Windows' list of apps) has the
  same look. It runs from a copy in `Windows\Temp`, deleted at the next start
  of Windows.
- **Silent:** `Hushwave-Setup-<version>.exe --silent`, `Uninstall.exe --silent`.
- **Logs:** `%TEMP%\Hushwave-setup.log`, `%TEMP%\Hushwave-uninstall.log`.
- **Driver:** installed only if Windows will load it: signed by Microsoft
  (`build-release.ps1 -DriverMode Production -DriverDir ...`), or Windows is in
  test mode. Otherwise the app is installed without it.

## Portable

`portable.txt` next to `hushwave.exe` makes it portable: settings and logs go
to `data\` beside it (`app/src/paths.rs`), and it does not start with Windows
unless asked to. It cannot contain the driver: drivers must be installed.

## Output without the driver

Settings > Output, "Automatic": Hushwave Mic if the driver runs, else an
installed virtual audio cable (VB-CABLE and similar, recognised by name in
`engine/src/devices.rs`). Any playback device can be chosen instead. Cables are
never offered as microphones, which would be a loop.

## Tested on 2026-12-17 with 0.1.0 (Windows 11, Secure Boot on)

Installation through the window, options off, reinstall over the running app,
update from an earlier build, a failing installation, removal through the
window, silent install / update / removal; nothing left behind but the user's
settings. Portable version from the zip.

Driver: both packages build; `infverif /w`, `/k` and `/h` pass; ring test with
fuzzing passes; Microsoft's code analysis (DriverRecommendedRules) was run and
its findings fixed or checked. Uninitialised-member notes are harmless because
`ExAllocatePool2` zeroes memory.

## Not tested, not done

- **The driver has never been loaded.** That needs Microsoft's signature or a
  PC / virtual machine with Secure Boot off (`tools\enable-test-signing.ps1`);
  then run `hushwave-driver selftest`, `stress` and `tools\driver-verifier.ps1`.
- Sending to a real VB-CABLE: none is installed here.
- Neither download is signed, so SmartScreen warns. See
  [signing.md](signing.md).
