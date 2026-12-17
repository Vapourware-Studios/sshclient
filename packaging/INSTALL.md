# Installing SSH Client

Download the file for your system from the
[latest release](https://github.com/Vapourware-Studios/sshclient/releases/latest).

SSH Client is open source and free. We don't pay Apple or Microsoft for
code-signing certificates, so both systems warn you the first time you open
it. The steps below get you past that once. Updates are still checked: the
app only installs an update signed with the project's own update key.

## macOS (12 Monterey or later)

1. Download `sshclient_<version>_darwin_aarch64.dmg` (Apple silicon) or
   `sshclient_<version>_darwin_x64.dmg` (Intel).
2. Open the `.dmg` and drag **SSH Client** into **Applications**.
3. Open SSH Client from Applications. macOS says it can't verify the app.
   Click **Done** (not "Move to Trash").
4. Open **System Settings → Privacy & Security**, scroll down to
   **Security**, and click **Open Anyway** next to the message about
   SSH Client. Confirm with your password or Touch ID.
5. Open SSH Client again and click **Open**.

You only do this once. On current macOS, right-click → Open no longer skips
the warning; use **Open Anyway** as above.

Keep the app in **Applications**. Updates replace the app where it is, and
an app started from the disk image or the Downloads folder can't update
itself.

After an update, macOS may ask again for **Local Network** access (needed
to reach servers on your own network) or for access to your keychain.
That's because the app isn't signed with an Apple certificate. Allow it
again.

With Homebrew: `brew install --cask vapourware-studios/tap/sshclient`, then
do steps 3 to 5. Homebrew installs update through `brew upgrade` (the app
runs it for you), and macOS may ask for **Open Anyway** again after one.

## Windows 10 and 11 (64-bit)

1. Download `sshclient_<version>_windows_x64-setup.exe`.
2. Run it. If **Windows protected your PC** appears, click **More info**,
   then **Run anyway**.
3. The installer installs for your user only (no administrator rights
   needed) and adds a Start menu entry.

If Microsoft Edge WebView2 is missing, the installer downloads it. An `.msi`
installer is also published for managed installs.

## Linux (64-bit Intel/AMD or ARM)

Pick one:

- **Debian, Ubuntu, Mint:**
  `sudo apt install ./sshclient_<version>_linux_amd64.deb`
  (`_arm64.deb` on ARM).
- **Fedora, openSUSE:**
  `sudo dnf install ./sshclient_<version>_linux_x86_64.rpm`
  (or `zypper install`; `_aarch64.rpm` on ARM).
- **Arch:** the `sshclient-bin` package from the AUR.
- **AppImage (any distribution):**

  ```sh
  chmod +x sshclient_<version>_linux_amd64.AppImage
  ./sshclient_<version>_linux_amd64.AppImage
  ```

  If it fails to start with a FUSE error, install FUSE 2
  (`sudo apt install libfuse2t64` on Ubuntu 24.04, `libfuse2` on older
  releases).

The app needs WebKitGTK 4.1 (`libwebkit2gtk-4.1-0`); the deb and rpm
packages pull it in.

**NVIDIA graphics:** if the NVIDIA driver is loaded, the app turns off
WebKitGTK's DMA-BUF renderer (and, on Wayland, the driver's explicit sync)
to avoid blank windows and crashes. To change this, start the app with
`WEBKIT_DISABLE_DMABUF_RENDERER=0`, or `SSHCLIENT_WEBKIT_WORKAROUNDS=off`
to turn off every workaround. If the window still stays blank, try
`WEBKIT_DISABLE_COMPOSITING_MODE=1`.

## Checking a download

Each release has a `SHA256SUMS` file. Compare it with
`shasum -a 256 <file>` (macOS) or `sha256sum <file>` (Linux), or
`Get-FileHash <file>` in PowerShell.
