# Signing the Hushwave Mic driver

Windows 10/11 x64 load kernel drivers only if they are signed in a way the
OS trusts. There are two configurations.

## 1. Test-signed (personal use, development)

`tools\build-all.ps1` (or `driver\build.ps1 -Mode TestSigned`) signs
`hushwavemic.sys` and `hushwavemic.cat` with a self-signed "WDKTestCert"
certificate that the WDK creates in your user certificate store.

To load it on a PC:

1. Turn **Secure Boot off** in the UEFI/BIOS setup. Windows ignores
   test-signing mode while Secure Boot is on.
2. In an administrator PowerShell, run `tools\enable-test-signing.ps1`.
   It adds the test certificate to *Local Machine → Trusted Root* and
   *Trusted Publishers* and runs `bcdedit /set testsigning on`.
3. Restart. "Test Mode" appears in the corner of the desktop.
4. Run `tools\install-driver.ps1`.

To undo: `tools\install-driver.ps1 -Uninstall`, then
`tools\enable-test-signing.ps1 -Disable`, then restart and turn Secure Boot
back on.

## 2. Production (attestation signing, for distribution)

Attestation-signed drivers load on any Windows 10/11 PC with Secure Boot on
and need no test mode. Microsoft signs the driver; you only need:

- A **Microsoft Partner Center** account enrolled in the *Windows Hardware
  Dev Center* program (free; requires company verification).
- An **EV code-signing certificate** (from DigiCert, Sectigo, GlobalSign, …)
  registered with that account, usually on a hardware token or cloud HSM.

Steps:

```powershell
tools\build-all.ps1 -DriverMode Production
# -> driver\out\Production\hushwavemic.cab  (inf + sys + pdb, unsigned)
signtool sign /fd sha256 /tr http://timestamp.digicert.com /td sha256 /a driver\out\Production\hushwavemic.cab
```

Then in Partner Center: *Hardware → Submit new hardware → upload the signed
CAB*. Select **Windows 10 x64** and **Windows 11 x64** and request
**attestation signing**; no HLK tests are needed. When it finishes,
download the signed package. It contains `hushwavemic.sys` and
`hushwavemic.cat`, signed by *Microsoft Windows Hardware Compatibility
Publisher*. That package is what the MSI installs: `tools\build-installer.ps1 -DriverMode Production -DriverDir <folder>` (see `docs\phase6.md`).

Notes:

- Attestation-signed drivers are not distributed through Windows Update,
  which is fine because the MSI installs the driver itself.
- Every driver change needs a new submission. Bump `DriverVer` (stamped by
  the build) and the `.rc` version each time.
- Run Driver Verifier (`tools\driver-verifier.ps1`) on the exact binary you
  submit.
