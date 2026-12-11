# CaCrRemote user guide

[Project overview](../README.md) · [中文](USER_GUIDE.md)

Start with [download and installation](../README.md#download). This guide covers connections and everyday controls. Some new features may not be included in released packages; check the notes for your version.

[Installation and permissions](#installation) · [Quick start](#quick-start) · [Direct IP](#lan-direct) · [Trusted devices](#trusted-devices) · [DeskHub](#deskhub) · [Session controls](#session) · [Settings and updates](#settings) · [Mobile touch controls](#mobile-input) · [Android](#android) · [HarmonyOS](#harmonyos) · [Windows headless hosts](#windows-service) · [Self-hosting](#self-hosting)

<a id="installation"></a>

## Installation details and permissions

Windows Setup prepares the Amyuni virtual display driver and standard VB-CABLE, reusing drivers already on the host. CaCrRemote attaches a virtual monitor when a headless session or privacy mode needs one. The portable edition prepares the drivers on first use.

**First launch on macOS:** follow the app prompts to grant **Screen Recording** (called **Screen & System Audio Recording** on newer systems) and **Accessibility** under **System Settings → Privacy & Security**. Reopen the app if prompted. These permissions allow desktop capture and remote keyboard/mouse input respectively.

To check permission status in CaCrRemote, open **Settings → General → Privacy → Manage system permissions**. If the screen stays black or remote input stops working after an upgrade, see [macOS permission repair](FAQ.md#repair-macos-permissions).

The macOS virtual microphone comes with the full installer, and Windows Setup prepares VB-CABLE. [See the microphone setup](#microphone-forwarding)

<a id="quick-start"></a>

## Quick start

### Connect from another computer by device ID

1. **Prepare the host.** Install and run CaCrRemote on the computer to control and select ID mode. Wait for the bottom status bar to show that the server is connected. Share the **Local ID** and **Password** shown under **Local Desktop** with the controller.
2. **Enter the remote ID.** On the controlling computer, enter the host's **9-digit ID** in **Remote Desktop → Remote ID**, then click **Connect**.
3. **Verify the password.** Enter the host's current connection password in the **Password** field beside **Remote desktop**, then click **Connect** and wait for the desktop to appear.
4. **View recent connections.** Use the buttons beside **Recent Connections** to switch between outgoing and incoming connections. The outgoing list opens by default and lets you reconnect, rename devices, edit groups, or remove records. The incoming list shows who connected to this computer and when. Each card shows the controller’s ID or, for direct IP connections, the source IP address. A new connection from the same source updates its card. Use **…** to rename or delete the record.

The eye button shows or hides the local password, the refresh button generates a new random password, and the pencil button lets you edit it. Passwords use **6 ASCII letters or digits**. Stay connected to the server when editing or refreshing a password. Wait for the change to succeed and the client to reconnect, then copy the current password. Controllers using the old password must enter it again.

Tick **Remember password** when connecting to store the password in the system credential store: the macOS Keychain or Windows Credential Manager. On the same computer, the password field may be left empty the next time you connect to that device, and CaCrRemote fills it from the store. Clearing the checkbox and connecting successfully once deletes the saved password. Entries are kept per device and per profile directory; they are never written to the connection record or other plain files.

Connection records themselves hold no password, and passwords left by older releases are not imported automatically: connect once with **Remember password** ticked to store one again. To replace a saved password, connect with the new one and complete authentication while the box is ticked. The store is available on macOS and Windows only; other platforms ask for the password every time. If the app’s signing identity changes, macOS may ask for Keychain access again; allow it.

<a id="lan-direct"></a>

### Connect directly over LAN

The regular Windows and macOS desktop clients can initiate and accept direct IP sessions. Android and HarmonyOS phones and tablets can initiate them. The controller and desktop host need mutually reachable IPv4 or IPv6 addresses. A signaling server connection is optional.

**From a phone or tablet.** Enable direct IP on the computer and copy its displayed address. Paste it into **Device ID, IP or hostname** on the mobile home screen, tap **Connect**, and enter the computer’s **Direct IP password**.

1. **Choose a connection mode.** In **Settings → General → Network**, select **IP direct only** or **ID and direct IP**. In dual mode, use the top-left button to open the Direct IP view.
2. **Get the host address.** Read **Local IP / Port** on the host. The copy button copies the full `IP:port`. If several addresses are available, choose one reachable from the controller.
3. **Connect and verify.** Enter an address such as `192.168.1.20:52888` or `[2001:db8::20]:52888` under **Remote IP or hostname**, click **Connect**, and enter the host's six-character password for this mode. Omitting the port uses **52888**. You can also enter a hostname such as `home.example.net` or `home.example.net:55001`. An IPv6-only DDNS name needs an AAAA record and reachable TCP negotiation and UDP media paths. On the same LAN, enter a name advertised by the host, such as `mini.local`. Windows desktop controllers can also look up these names using multicast DNS.
4. **Reconnect.** Desktop clients show separate recent connections for ID and IP modes. Records never contain the password, so you enter it again on the next connection. Cards let you reconnect, rename devices, or remove records.

For hostname connections, recent entries retain the hostname and port and record the host’s TLS public key after a successful connection. If the address changes, reconnect through the same entry. If the key changes, verify the fingerprints before entering the password again. On the host, run `openssl x509 -in certificate.pem -noout -pubkey | openssl pkey -pubin -outform DER | openssl dgst -sha256` in the direct connection configuration directory to verify the fingerprint.

<p align="center">
  <img src="images/desktop-lan-password-en.png" width="720" alt="Direct IP password field and connect button with demonstration LAN devices in the background" />
</p>

**Addresses and ports:** use **Switch IP** to choose the displayed address and **Edit port** to change its port. By default all interfaces share one port. When **Listen on all IP interfaces** is disabled, the app listens on available physical-interface IPv4 and IPv6 addresses simultaneously and saves a separate port for each IP. Selecting a displayed address keeps the others listening. The first port assignment for an IP tries **52888**; if busy, it allocates and saves an available port. A conflict on an already saved port is reported and requires a manual change. Valid ports are **1–65535**; failed changes preserve the previous settings. Connect using the actual port displayed on the host. The LAN firewall must allow CaCrRemote's TCP negotiation connection and UDP remote-control traffic.

**Hosting a desktop in Docker bridge mode.** Start CaCrRemote in the container with `MINIRTC_DIRECT_UDP_PORT_RANGE=47570-47601`. If the desktop shows TCP port `52888`, publish `-p 21118:52888/tcp -p 47570-47601:47570-47601/udp` and connect to `HOST_IP:21118`. Allow the controller through the firewall on those ports and use builds with Docker address translation support on both ends.

The UDP range includes both endpoints. Publish each UDP port under the same number on the host. A single port is also valid and can be reused once the previous session releases it. Reserve multiple UDP ports for concurrent sessions or rapid reconnects. With the variable unset, the OS assigns ports dynamically. An invalid setting or an exhausted range causes the incoming direct session to fail.

**Listen on all interfaces:** enabled by default, this shares one port across Ethernet, Wi-Fi, VPN, and virtual interfaces. Editing any displayed address’s port changes the shared port. Turning it off restores separate physical-interface ports. Save to apply changes. Use the actual displayed address, not `0.0.0.0` or `::`. Both VPN ends must allow TCP and UDP; loopback remote control and automatic public NAT traversal are not supported.

**IPv6 addresses:** use `2001:db8::20` with the default port, or `[2001:db8::20]:52888` with an explicit port. Link-local addresses need the controller’s interface zone, for example `[fe80::1234%14]:52888` or a supported name such as `%en0`. Replace a copied host zone with the controller’s interface index or name for that network.

**Passwords:** direct IP has its own **six-character, case-sensitive ASCII letter/digit password**. A missing password is generated automatically. Use the eye, refresh, and pencil buttons to show/hide, randomly generate, or customize it. A successful change applies immediately without restarting or connecting to a server. Controllers using the old password must enter the new one.

**ID connections only** closes IP sessions and releases their listening ports. Switching back to **ID and direct IP** restores the saved IP password and ports. In dual mode the top-left button selects the connection view.

**IP direct only** closes active ID sessions and stops public and self-hosted ID signaling. IP sessions keep using the direct password and the configured trusted-device policy. Choose another mode to resume ID access.

- On **Windows**, select **IP direct only** in the installed Release client and save to keep using the host’s LAN address, port and direct IP password after a restart. Without a physical monitor, the virtual display driver prepared by the installer provides a capture surface. Installed builds can enable the Windows service and pre-sign-in access; see [Windows lock screen and pre-sign-in access](#windows-service).
- **This is not a network firewall.** ID password changes, device presence, and announcements require signaling and are unavailable in IP-only mode. IP passwords and trusted-device authentication still work locally. Independent app update checks and links can still use the network.

<a id="deskhub"></a>

## DeskHub: view and control multiple devices

Click **DeskHub** at the top left of the main window to open a separate window. The connection window remains available for ordinary remote sessions and global settings. DeskHub saves its device membership, groups, order, and window layout; connections must be started manually after relaunching.

1. **Add devices.** Choose **Add → Add by device ID**, enter an ID, password, and optional group, then click **Add and connect**. Connection records do not store passwords. For a direct connection, choose **Add → Add by IP**, enter an IP address or hostname with an optional port, and use the remote computer’s direct IP password. Alternatively, choose **Add from recent** and import multiple records; use **Select → Connect** to connect after importing.
2. **Arrange the view.** Switch from **All devices** to a group, drag grid dividers to resize all previews, or drag a device onto another to swap positions. **Compact** hides device names and management controls; fullscreen provides more viewing space. Changing pages keeps connections open.
3. **Enlarge and control.** Click a preview to open a read-only enlarged view. Switch devices with the thumbnails above it, and drag the divider to resize the two areas. Click **Control** to send keyboard and mouse input. Click **Release** or press **Ctrl / ⌘ + Shift + Esc** to release; switching devices or losing window focus also releases control.
4. **Apply batch actions.** Click **Select**, choose devices or **Select all**, and connect, disconnect with **Close**, or use **More** to mute / unmute or send a file. **Select all** includes every page in the current group; switching groups clears the selection.

<p align="center">
  <img src="images/desktop-deskhub-focus-en.png" width="960" alt="DeskHub enlarged view with thumbnails above the main preview and View only status, Group control, and Control buttons; screens are illustrative" />
</p>

**Group control:** click **Group control** in the enlarged view to mirror input from the current device to **all connected devices**, including other groups, pages, and connections not displayed in the wall. The scope is independent of the batch selection. Devices receive the same coordinates and keys without additional scaling for different screen sizes. Releasing control also ends group control.

DeskHub connections are muted by default. Enable sound with **Select → More → Unmute**. The bottom **Network** button shows direct / relay mode, encryption, receive/send rates, video latency, packet loss, resolution, and frame rate for all connected devices. For the full single-session toolbar, including display switching and privacy screens, click a connected device under **Recent Connections** in the main window to open its separate session window.

**Closing DeskHub disconnects all remote devices and closes session windows sharing those connections; minimizing it keeps connections open.** The disconnect scope includes all groups and pages, regardless of selection. See the [DeskHub guide](deskhub.md) (Chinese) for further controls, preview behavior, and compatibility details.

<a id="session"></a>

## Session controls

Each connection opens its own control window. The first connection uses the default window size. Reconnecting restores the last windowed size for that device. You can view multiple devices at once. Focus a window to direct keyboard and mouse input to that device. Closing a control window disconnects that device and leaves the other connections running. If DeskHub is using the device, its preview stays connected. Expand the control bar if it is collapsed, and hover over icons to see their tooltips.

| Control | Action |
| --- | --- |
| Display tabs in the title bar | Select a tab to switch monitors. Use its detach button to move that monitor to a separate window. At least one monitor stays in the main window. Close a detached window to return its tab. Click, drag, scroll or type in the detached window to control that monitor. View-only mode applies to all windows in the session. |
| View only | Click the monitor with an eye in the session toolbar to turn on view-only mode. The button is highlighted while the mode is on. Click it again to resume control. You can still listen to audio, switch monitors and adjust video quality. |
| Speaker | Play / mute remote audio |
| Microphone | Send the controller's default microphone to a host application. See [Microphone forwarding](#microphone-forwarding). |
| Folder | Open the dual-pane file browser and transfer files or folders between local and remote directories |
| Game mode | Click the gamepad, then move the mouse into the remote picture to turn continuously. Click the gamepad again to cancel while the pointer is on the toolbar. During play, press **Esc** or switch windows to exit. Available when the host supports relative mouse input. |
| Video settings | Adjust video quality, capture frame rate, supported remote display resolution, and video preference |
| Network statistics | Inspect traffic, packet loss, frame rate, resolution, direct / relay mode, encryption status, the remote encoder, and the local decoder |
| Privacy screen | Enable or disable the host's privacy screen; hover to see its status and available actions |
| Fullscreen | Toggle the current session window with `Globe+F` on macOS or `Ctrl+Alt+F` on Windows, including in view-only mode. During Windows remote control, Ctrl and Alt are forwarded normally and F is handled locally. |
| Disconnect | End the current remote session |

**Physical keyboards and local shortcuts.** Click the remote picture and keep the session window in front. While capture is active, Windows and macOS with Accessibility permission can intercept and forward standard F1–F12 keys, navigation keys, and shortcuts delivered to the app. If the top row on a Mac controls brightness or volume, hold Fn or Globe to send a standard function key.

Text committed by the controller's input method (Chinese, Japanese, and so on) is sent to the remote host as text. For a Windows host, composition and candidate selection happen locally on the controller; only the committed text is injected remotely.

On macOS, fullscreen moves the session into its own Space. Swipe left or right with three fingers on the trackpad to switch between that Space and the desktop.

**Settings → General → Interface → Immersive fullscreen** is on by default. The local menu bar and Dock stay hidden and the session toolbar starts at the bottom. To switch monitors or open a separate display window, leave immersive fullscreen and use the display tabs in the title bar. To use Split View alongside a local app, turn off immersive fullscreen and save. If the session is already fullscreen, exit fullscreen first, then choose Split View from the green window button. The menu bar and Dock return to their usual behavior the next time the session enters fullscreen.

Turning on **View only** releases held keys and mouse buttons, stops microphone forwarding and pauses clipboard sync for this connection. Resume control to turn the microphone back on, start a file transfer or change the remote display resolution.

When a controller connects, the host shows **Controlled** and the number of connected devices to the left of the **☰** menu in the upper-right corner of the main window. Select **Controlled** to open a dropdown listing the controllers. From there you can send a file or disconnect a session. Click outside the dropdown or press Esc to close it.

Desktop clients sync copied text and files in both directions by default. **Settings → General → Privacy → Clipboard sync** controls clipboard access for all connections on this computer. When it is on, use the session toolbar to turn sync on or off for the current device. CaCrRemote remembers this choice when you reconnect. Turning sync off for a device revokes its outstanding file offers. Turn it back on to share the next copy without reconnecting. Configure the receiving directory under **Settings → General → File Save Path**. Closing the main window hides it and keeps the app running; use the system tray or menu-bar exit command to quit completely.

Windows and macOS desktop clients support bidirectional file copy and paste when both ends use a version with on-demand pasting. Copy files in the system file manager and return to the current remote session to synchronize the file list only. The transfer starts when you paste on the other computer, using the context menu or `Ctrl+V` on Windows and `⌘V` in macOS Finder. A compact receiving progress card appears on the destination computer, and the original paste continues automatically after downloading; no second paste is needed. You can also copy remotely and paste locally without opening the transfer window.

Copy up to 128 regular files at a time; use the dual-pane transfer window for folders. Clipboard transfers copy files without deleting their sources. Cancel the whole batch from the receiving card. The card closes automatically after completion or cancellation; no sending progress window appears on the source. Keep both CaCrRemote apps and the connection running until pasting finishes. Downloaded files are cached for repeated pastes and cleaned up when the clipboard is replaced, the session disconnects, or CaCrRemote exits. A newer clipboard copy invalidates the old file list. Background sessions and DeskHub previews do not receive locally copied files.

On macOS, paste into a local folder in Finder; existing files are preserved by adding a numbered suffix to conflicting names.

On Windows, the main window and remote control windows use separate taskbar groups, so you can switch to or minimize either window independently. Closing the main window leaves the remote control window and its connections running; reopen the main window from the system tray. The remote control button appears only while the session window is present; use the main window's button to pin the application.

On macOS, CaCrRemote keeps one application icon in the Dock. The main and remote control windows can be switched and minimized independently and do not automatically merge into native window tabs. Closing the main window keeps the Dock icon while another window is visible or minimized, and remote connections continue running. Once all windows are closed, the application remains in the menu bar, where you can reopen the main window.

For H.265, Windows can use Media Foundation. CUDA-enabled Windows builds can use NVIDIA codecs. Macs use VideoToolbox.

Network statistics show the host encoder and controller decoder actually in use, including software fallback. These details can help diagnose video performance. “—” means the information is unavailable or the host version does not support reporting it.

On a Windows 11 host, turn on the speaker in the session toolbar to hear apps, including those routed to VB-CABLE. With **Sound on controller only** enabled, CaCrRemote captures and mutes the host's default playback device. Set `CABLE Input` as the default output to hear it in this mode.

<a id="microphone-forwarding"></a>

### Microphone forwarding

Use your microphone in a call, recording, or browser app on the remote computer. macOS and Windows desktop hosts are supported, and you can also share from an Android or HarmonyOS phone or tablet.

1. **On the controller**, connect and click the microphone button in the session toolbar (it changes to **Stop sharing microphone** while active). On mobile, open the floating session menu and tap **Share microphone**. Allow CaCrRemote to use the microphone if prompted. CaCrRemote uses the controller’s default audio input.
2. **On the host**, open the app you want to use and select the device listed below in its microphone list. After enabling sharing on the controller, speak into its microphone and check that the host app’s input meter moves.
3. **To stop sharing**, click the microphone button again or disconnect. On mobile, entering the background or switching to view-only mode also stops sharing. Tap the microphone control to share again. Sharing starts off in every new session. One controller at a time can share a microphone with a host. The speaker button separately controls the audio you hear from the host.

CaCrRemote does not change the default recording device on a Windows host automatically; select `CABLE Output` in the host app when needed. When sharing stops or the last controller disconnects, CaCrRemote releases the audio stream but leaves the virtual driver installed for the next session.

| Host | Microphone to select in the host app | First-time setup |
| --- | --- | --- |
| macOS | `CaCrRemote Microphone` | The CaCrRemote installer includes the virtual microphone. |
| Windows | `CABLE Output (VB-Audio Virtual Cable)` | Windows Setup prepares VB-CABLE. If the device is missing, run the CaCrRemote installer again and complete the audio driver setup. VB-CABLE is donationware from VB-Audio. [Support the author or buy a license](https://vb-audio.com/Cable/). |

<a id="macos-virtual-microphone"></a>

#### Check the virtual microphone on a Mac host

Open macOS **System Settings → Sound → Input**. If `CaCrRemote Microphone` is listed, select it in the meeting or recording app. **When connecting to the same Mac for a test**, keep the physical microphone as the system default input and select `CaCrRemote Microphone` only in the recording app.

- **The virtual microphone is not listed.** Reinstall CaCrRemote with the full installer; it includes the `CaCrRemote Microphone` HAL driver, while the portable edition does not. Reopen the recording app afterwards.
- **It was installed, but Sound → Input does not list the device.** Try restarting the audio service on the host Mac. This briefly interrupts all audio on that Mac, so finish any calls or recordings before running this command in Terminal.

  ```sh
  sudo killall coreaudiod
  ```

  Once the device appears in **Sound → Input**, reopen the recording app and select `CaCrRemote Microphone`. If the system still does not list the device, restart the Mac.

When sharing stops or the controller disconnects, CaCrRemote releases the audio stream without uninstalling the driver; the next session can use it right away.

#### Select the microphone on a Windows host

Select `CABLE Output (VB-Audio Virtual Cable)` in the host app’s microphone list. Windows Setup prepares VB-CABLE; if the device is missing, run the CaCrRemote installer again and complete the audio driver setup, then confirm that both `CABLE Input` and `CABLE Output` are enabled under **Settings → System → Sound** in Windows. CaCrRemote does not switch the default recording device automatically; choose it manually when needed.

### Browse directories and transfer files

Drag one or more local files onto the remote screen in the control window. Drop them **on a folder icon** to send them into that folder, or **on empty space in an open folder** to send them into the current directory. All files in the drop use the same destination. Name conflicts create separate copies.

The controller supports Windows and macOS. Supported destinations include Windows File Explorer and macOS Finder. Finder requires Accessibility permission and may also require permission for CaCrRemote to automate Finder to read the window’s current directory. If CaCrRemote cannot identify the destination, choose it in the dual-pane file browser. Older hosts need an update to receive files at the drop location.

Open the folder button in the session toolbar to view local and remote file lists side by side. Enter a path, go to the parent directory, filter by name, select files or folders, then click **Send to remote** / **Send to local**, or drag between panes. The destination directory must exist; conflicting names are saved under an alternate name. Remote directory browsing requires a compatible host.

The task list shows transfer status and progress, with controls to cancel unfinished tasks and clear completed records. Paths, filenames, and completion states in the image are illustrative.

<p align="center">
  <img src="images/desktop-files-en.png" width="960" alt="File transfer window with local and remote file lists, transfer direction, and task status; all data is illustrative" />
</p>

### Adjust video during a session

After connecting, open **Video settings** (the sliders icon) to change quality (low, medium, or high), target frame rate, and adaptation preference (frame-rate priority, quality priority, or balanced). Hosts with high frame rate support offer **30 / 60 / 120 / 144 FPS**. Older hosts with live video settings offer 30 / 60 FPS. The visible frame rate depends on how often the content changes, both displays’ refresh rates, encoding and decoding performance, and network conditions.

The desktop controller remembers the quality, target frame rate, and adaptation preference confirmed by each host. For example, choosing 120 FPS requests that rate again after a reconnect or controller restart. A host that supports only 30 / 60 FPS receives a request for at most 60 FPS.

In Network status, Display FPS shows how many new frames the window presents each second. Hover over the label or its value to see the target FPS acknowledged by the host and the rate at which the controller receives decoded frames. An idle desktop may produce few or no new frames. Use continuously moving content to test high refresh rates. For example, if the target and decode rates are near 120 while display FPS stays near 60, check the controller’s display refresh rate and rendering path.

Adjust horizontal and vertical scrolling under **Video settings → Scroll sensitivity**. The controller remembers the value for each host and restores it on reconnect. DeskHub group control uses each host’s own scroll sensitivity.

When controlling macOS from Windows, you can enable **Swap Ctrl and Command** under **Video settings** (or **Settings → Keyboard** in the main window) to map local `Ctrl` to remote `Command` and the Windows `Win` key to remote `Control`. When controlling Windows from macOS, the same setting maps local `Command` to remote `Ctrl` and local `Control` to remote `Win`.

For Windows and macOS hosts, **Video settings → Resolution** also lists supported desktop resolutions for the selected monitor. Changes take effect without reconnecting; when the last controller disconnects, the display mode from before the first change is restored. Choices come from the monitor or virtual display server; no additional modes are created for virtual screens that expose only one mode.

<p align="center">
  <img src="images/desktop-stream-video-settings-en.png" width="800" alt="Current session video menu with resolution, quality, capture frame rate, and video preference; the background is a public page used for demonstration" />
</p>

Desktop and native mobile controllers remember confirmed resolutions per remote device and display. On reconnection, a saved mode is requested again if still supported. The host still restores the original mode when the last controller disconnects.

<a id="settings"></a>

## Client settings and updates

Open **☰ → Settings** in the top-right corner, choose **General / DeskHub**, and click **Save** to apply changes. Switching tabs preserves pending changes; **Cancel** discards them. General settings are grouped into interface, video, networking, and further sections available by scrolling. Configure codecs and connections before connecting; some settings are disabled during an active session. Adjust ordinary session quality, frame rate, and video preference from its toolbar.

<p align="center">
  <img src="images/desktop-settings-en.png" width="720" alt="Updated General settings with General and DeskHub tabs, language, video codec, and networking options" />
</p>

| Setting | Purpose |
| --- | --- |
| Language | Follow the system by default, or select Simplified / Traditional Chinese, English, Russian, Japanese, Korean, German, French, Spanish, Brazilian Portuguese, Turkish, or Hebrew. See [localization](../localization/README.md) (Chinese) |
| Video Encode Format | Choose H.264, H.265, or AV1. The default, H.265, falls back to H.264 when either peer lacks support. Select H.264 to use it exclusively. Upgrading maps the combined H.264/H.265 setting to H.265 and preserves AV1. Windows builds support hardware AV1 encoding and decoding on compatible GPUs. Macs encode AV1 with SVT-AV1 and can decode it in hardware on supported models. Desktop software fallbacks are SVT-AV1 for encoding and dav1d for decoding. |
| Low-load encoding | On by default. New desktop connections prefer the encoder’s low-load settings when available. |
| Pause video when minimized | On by default. Minimizing a regular control window reduces local video decoding work. Remote audio stays on when the window loses focus or is minimized. Use the speaker button in the session toolbar to mute it. |
| Swap Ctrl and Command on Windows | Available on macOS, off by default. When controlling Windows, `Command` sends `Ctrl` and `Control` sends `Win`. You can also change this in the session toolbar’s Video settings menu. |
| Swap Ctrl and Command on macOS | Available on Windows, off by default. When controlling macOS, `Ctrl` sends `Command` and `Win` sends `Control`. You can also change this in the session toolbar’s Video settings menu. |
| Connection mode | ID connections only, IP direct only, or ID and direct IP. New installations default to ID and direct IP. |
| Force Relay | When off, automatically select a connection path with P2P and TURN relay fallback; when on, use relay connections only |
| Save remote screen previews | On by default. When disabled, the thumbnail area shows the remote device’s platform and existing previews are cleared; connection records and passwords are preserved |
| Sound on controller only | Off by default. Enable and save on the host. Muting starts with the first listener and ends when the last listener stops or disconnects. On Windows this covers the default output. Apps routed to other devices can still play locally. macOS requires version 14.2 or later and permission to record system audio. |
| Privacy screen on connect | Off by default. Enable it to turn on the privacy screen when a controller connects. The controller can also toggle it from the session toolbar. |
| Privacy screen mode | Windows and macOS default to **Privacy notice**, and also offer **Black screen** or **Turn off physical displays**. After selecting **Turn off physical displays** and saving, the next privacy screen isolates the physical displays with the CaCrRemote virtual display driver on Windows (inserting the driver requires administrator rights; headless hosts usually already have it) and with the built-in virtual display on macOS 14 or later. Ending privacy or disconnecting restores the displays. |
| Allow privacy screen unlock while controlled | Lets someone at the computer exit the privacy screen with the local keyboard shortcut. Applies to every privacy screen mode. |
| Lock screen on disconnect | Off by default. When enabled, CaCrRemote requests a desktop lock after the last controller disconnects, on desktops that support locking. |
| Network proxy | In Network settings, select the system proxy or enter a manual HTTP or SOCKS5 endpoint. Enter credentials separately if needed. Check tests the draft against the ID signaling service. Save applies it to incoming and outgoing ID sessions on this computer. Select No proxy to restore your previous connection policy. |
| Self-Hosted Config | Click Edit to set the server address and signaling port, then enable the switch on the right |
| Auto Start | Enables or disables the login item as soon as you save. Windows registers an elevated logon task (a Run entry in debug builds); macOS installs a LaunchAgent. The client starts in the system tray after the user signs in. The Windows service and pre-sign-in access use the separate **Pre-sign-in access** switch in the same group. |
| Restart after abnormal exit (daemon) | Enables or disables automatic restart after an abnormal exit as soon as you save, with no program restart needed; a normal quit or sign-out does not restart the client. |
| File Save Path | Choose where received files are saved |

With a network proxy enabled, the computer connects to both signaling and the TURN/TCP or TURN/TLS relay through that proxy. The proxy must permit both destinations. A successful check confirms ID signaling connectivity. Relay connectivity is verified when a session starts. HTTP 403 means the proxy refused the displayed target. HTTP 407 means it requires authentication. The default public signaling port is TCP 9099. Self-hosted connections use the configured port.

An existing HTTP proxy keeps its signaling-only behavior after upgrading. To route video, audio, input and files through the proxy, select manual mode and save. System mode reads a fixed proxy endpoint. Networks that require PAC/WPAD or per-destination exceptions need a manual endpoint suitable for both services. HTTP Basic and SOCKS5 username/password credentials travel over the client-to-proxy TCP connection. Use these modes over a trusted network.

On Android and HarmonyOS phones and tablets, open **Settings → Server → Network proxy**. Existing HTTP addresses initially apply only to signaling. To route a remote session, enable **Use proxy for remote sessions**, enter an HTTP or SOCKS5 proxy that permits unauthenticated access, and tap **Done**. Clear the address to restore direct access.

The connection mode in the Network group is independent of the relay settings used for ID connections:

<p align="center">
  <img src="images/desktop-settings-network-en.png" width="720" alt="Network connection settings" />
</p>

<details>
<summary>Advanced: adjust initial connection bandwidth</summary>

Most users can keep the defaults. Try the session’s video quality and frame rate controls first.

Quit the client, edit the `[Settings]` section in its cache directory's `config.ini`, then restart:

```ini
[Settings]
direct_start_bitrate_bps = 2500000
relay_start_bitrate_bps = 1500000
disable_receiver_padding_probing = true
```

Both values are in bps and set the local native media sender's initial congestion-control estimate for P2P / direct IP and TURN relay paths, respectively. Desktop defaults are 2.5 Mbps and 1.5 Mbps; the accepted range is 300000–20000000. Missing or invalid values use the corresponding default, which is written to the file on startup. If an entered value is invalid, a dismissible notice at the bottom of the main window lists the affected setting and its default. You can still connect to a device while the notice is visible. Network feedback continues to adjust bandwidth, and DeskHub bandwidth budgets still apply. To change the stream you watch remotely, edit the host that sends the video.

The file is in `~/.cache/CaCrRemote/` on macOS (`CaCrRemote/` under `XDG_CACHE_HOME` when set), and `%LOCALAPPDATA%\CaCrRemote\cache\` for installed Windows Release builds. Windows Debug builds use `cache/` under the working directory; portable builds use `data/` beside the executable.

These settings apply to the current user; restart the client after editing them. With **Pre-sign-in access** enabled, saving settings publishes the shared host configuration to the machine host, while manual edits to `config.ini` are not synchronized automatically.

The desktop default for `disable_receiver_padding_probing` is `true`, suppressing padding probes on connections that have not yet sent local video. Set it to `false` to restore receiver-side padding probes. After local video starts, normal probing and bandwidth recovery during static content remain available. Missing or invalid values use the default; existing explicit settings are preserved. It applies to native direct and relay connections and uses the configuration locations and restart procedure above.

</details>

### DeskHub video transmission

Use **Settings → DeskHub** to configure wall sessions together. Saving applies changes immediately to current DeskHub sessions and future connections; ordinary connections are unaffected.

| Setting | Purpose |
| --- | --- |
| Resolution limit | Auto, 320 × 180, 640 × 360, 1280 × 720, 1920 × 1080, 2560 × 1440, 3840 × 2160, or Original resolution; Auto adapts to grid / enlarged views, while fixed limits preserve aspect ratio without upscaling the source |
| Frame rate | Follow device settings, or choose 15 / 30 / 60 / 120 / 144 FPS |
| Video budget | Defaults to 20 Mbps; choose 2 / 5 / 10 / 20 / 50 / 100 Mbps, shared by compatible DeskHub sessions with priority for enlarged views. Audio, file transfers, and ordinary connections are excluded; this is not a hard limit on instantaneous traffic |

<p align="center">
  <img src="images/desktop-settings-deskhub-en.png" width="720" alt="DeskHub video settings with Auto resolution, Follow device settings frame rate, and a 20 Mbps video budget" />
</p>

Devices supporting preview subscriptions can pause video while their views are hidden and resume when visible. Older hosts fall back according to their capabilities, so not every resolution, frame-rate, or bandwidth setting will apply.

### Check for updates

CaCrRemote checks for new versions on startup. You can also open **Menu → About → Check for updates** and read the release notes. Follow the available install or download option. Save work and finish file transfers before installing; connections will be interrupted. See the [update guide](UPDATER.md) (Chinese) for recovery steps.

<a id="feedback"></a>

### Feedback and diagnostic logs

Open **☰ → Feedback & suggestions → Export diagnostic logs** in the main window and open the ZIP at the path shown. For Windows capture issues, start with the application log. The archive currently contains the application's current log and rotated backups.

The archive includes current logs and up to three rotated files per log. The newest backup ends in `.1.log`. Log contents are limited to 24 MiB in total. Larger collections retain the end of each file, with more space for current logs and newer backups. `environment.txt` lists the version, source revisions, each exported log’s time range, and any truncation or read failures.

The archive contains unredacted logs. Review them before selecting **Give feedback on GitHub**. Include the time of the issue, both operating systems and versions, and the connection mode in your report.

<p align="center">
  <img src="images/desktop-feedback-en.png" width="720" alt="Feedback and suggestions with GitHub feedback and diagnostic log export buttons" />
</p>

<a id="trusted-devices"></a>

## Trusted devices and pairing

If the computer enables **Only allow trusted devices**, first copy the controller’s pairing information, add it to the computer’s trusted list, and compare fingerprints. On desktop, open **Settings → General → Privacy → Manage trusted devices**; on Android and HarmonyOS mobile, open **Settings → This device’s pairing info**. The connection password is still required.

Check that every controller you intend to use supports pairing before enabling the restriction. See the [pairing and migration guide](CONNECTIONS.md#trusted-devices) (Chinese).

<a id="mobile-input"></a>

## Touch controls on phones and tablets

The native Android and HarmonyOS controllers offer these input modes in the floating session menu.

| To do this | Choose this mode |
| --- | --- |
| Watch without sending input | Turn on **View only** in the floating menu. The menu closes. Pinch to zoom the local view and drag with two fingers to pan while zoomed in. CaCrRemote releases held keys and buttons and pauses remote keyboard, pointer, touch and game input for this connection. Open the menu and tap **View only** again to resume control. |
| Move the pointer or click a specific spot | **Relative mouse** moves the pointer like a trackpad. **Absolute mouse** clicks where you tap, including when the mouse bar is visible. |
| Click a small target precisely | Show the **Virtual mouse**. In relative mode, slide a finger across the video to aim the arrow, then press the virtual left button. |
| Move the mouse buttons with the pointer | The panel starts in the lower-right corner. Drag its top edge to reposition it. Turn on **Virtual mouse buttons follow the pointer** in **Session settings → Mouse control** to move the pointer and panel together. |
| Pinch to zoom inside a remote app | Turn on **Native touch**. The remote app receives the touch contacts and handles the gesture. Outside game mode, turn it off to return to mouse gestures. |
| Select a point on a map in game mode | On a host that supports touch input, open **Game mode** and tap a waypoint outside the controls. You can tap while holding the stick and swipe open space to turn. Also turn on **Native touch** to drag or pinch the map. |
| Play with a stick and action buttons | Open **Game mode**. The stick defaults to WASD. In the floating menu, tap **Edit game controls** to move, resize or rebind controls. Use **Layout profiles** to keep multiple layouts. Tap the checkmark to resume play. |

On Android and HarmonyOS phones and tablets, open **Settings → Session settings**, select a recent device, and turn on **Use device-specific settings** to start it with a copy of your global defaults. Changes to input and video settings then apply to that device. Turning the switch off clears its custom settings and restores the global defaults. In-session changes to video quality, frame rate and adaptation preference are saved after the host confirms them.

**Settings → Enter Picture in Picture when switching apps** is on by default for all remote devices. Turn it off to hide the remote screen when you leave CaCrRemote.

**Native touch** appears when the host reports support. Windows requires a regular user desktop with touch injection support. For a Mac host, use relative or absolute mouse mode.

<a id="android"></a>

## Native Android controller

The Android client supports Android 8.0+ arm64 phones and tablets. Install the signed APK from the [website](https://github.com/cacr92/CaCrRemote/) or [GitHub Releases](https://github.com/cacr92/CaCrRemote/releases). See the [Android build guide](../apps/android/README.md) (Chinese) to build it yourself.

1. Run CaCrRemote on the computer. Enter its device ID on the phone, connect, and enter its password.
2. Choose relative mouse (trackpad) or absolute positioning in Settings. Use long-press for right-click, two fingers to scroll, and pinch to zoom. External keyboards and mice are supported.
3. Open the floating menu to switch displays, adjust video quality and frame rate, use the virtual mouse, send and receive files, inspect network statistics, and send clipboard text. Use the save action to export received files.
4. When switching apps, an active session uses system Picture in Picture when available, with a foreground service and notification as a fallback. Closing the Picture in Picture window or failing to start background session support ends the session.

Android can receive H.264 and AV1 video. Devices with hardware HEVC decoding can also negotiate H.265. The Android app acts as a controller only. Use **Privacy screen** in the floating menu to toggle the computer’s local cover and block its local keyboard and mouse when supported. The button shows the state confirmed by the computer.

<a id="ios"></a>

## Native iOS / iPadOS controller

The native iPhone and iPad client supports iOS 16+ and acts as a controller only. Install it from the App Store or build and sign it with Xcode using the [iOS build guide](../apps/ios/README.md).

1. Run CaCrRemote on the computer. Enter its device ID on the iPhone or iPad, connect, and enter its password.
2. Choose relative or absolute mouse control in Settings, and open the floating menu to switch displays, adjust video, send and receive files, toggle the privacy screen, and use **Native touch** or **Game mode**.
3. Sessions continue in Picture in Picture when you switch apps; change this under **Settings → Enter Picture in Picture when switching apps**.

iOS and iPadOS devices cannot act as hosts. Video uses H.264, H.265 when VideoToolbox reports hardware HEVC decoding, and AV1 through VideoToolbox or dav1d. Trusted-device pairing is available under **Settings → This device’s pairing info**.

<a id="harmonyos"></a>

## HarmonyOS support

HarmonyOS controllers are development builds for phones and tablets only and need building and signing before installation. HarmonyOS PC controllers and hosts are not provided.

| Client | System and architecture | Features |
| --- | --- | --- |
| HarmonyOS phones / tablets | API 20+, arm64 | Native mobile controller with remote video/audio, touch and external keyboard/mouse input, display switching, text clipboard, and bidirectional file transfer |

Mobile clients use the system file picker to send and export files.

These are development builds. Follow the [HarmonyOS build guide](../apps/harmony/README.md) to build and sign them with DevEco before installation. Physical-device and long-session validation are ongoing. See the [mobile feature guide](../apps/harmony/MOBILE_PARITY.md) for platform differences and validation coverage (Chinese).

<a id="windows-service"></a>

## Windows capture and headless hosts

The Windows desktop client captures with Windows Graphics Capture (falling back to GDI) automatically; no manual setting is required. Without a physical monitor, the Amyuni `usbmmidd_v2` virtual display driver prepared by the installer provides a capture surface. If the driver is unavailable, resolution or frame rate may be limited.

### Lock screen, sign-in screen and pre-sign-in access

Installed builds provide the **CaCrRemoteService** Windows service, which reports the lock/sign-in/credential/secure-desktop state and forwards `Ctrl+Alt+Del` and keyboard/mouse input. The service uses the same device ID and password as the client; Windows automatic logon is not required, and the Windows account password is never stored. The installer registers the service for on-demand start and the client starts it on launch; without unattended mode it exits once no CaCrRemote client process remains.

Turn on **Pre-sign-in access** in **☰ → Settings → System** and save. The client publishes the current identity and host settings, installs or repairs the service, switches it to automatic startup and starts the unattended host. Register an ID or connect to the server once first; otherwise the switch asks you to connect once to obtain a device ID. Turning the switch on or off needs administrator rights. If the client reports that an administrator terminal is required, quit and run CaCrRemote as administrator, or open an administrator PowerShell in the install directory:

```powershell
.\CaCrRemote.exe --unattended-enable
.\CaCrRemote.exe --unattended-status   # device ID, password, running/online, controller count
```

Once enabled:

- You can connect with the same device ID and password before any user signs in. Screen, keyboard/mouse, multi-monitor switching and secure-desktop control (including `Ctrl+Alt+Del` and sign-in input) are available.
- Unattended mode does not provide sound, file transfer, clipboard or the privacy screen. Those features come from ordinary desktop hosting after sign-in.
- After sign-in, the auto-started (or administrator-run) client attaches to the machine host and keeps the same ID and password. To use sound, files, clipboard or the privacy screen, turn **Pre-sign-in access** off and host as an ordinary desktop.
- After sign-out, a user switch or an abnormal exit, the service restarts the unattended host. The connection may drop; reconnect to the same ID. Startup keeps retrying while the network is unavailable.
- The unattended identity and settings live in `%ProgramData%\CaCrRemoteUnattended`, accessible only to SYSTEM and Administrators; logs are in `%LOCALAPPDATA%\CaCrRemote\logs\unattended`. With a self-hosted server, install its root certificate in the local machine trust store.

Turning **Pre-sign-in access** off stops the unattended host and returns the service to demand start. Turning off ordinary **Auto Start** does not disable unattended mode. To remove it completely, quit the client, stop and uninstall the service, then run `.\CaCrRemote.exe --purge-unattended-profile` as administrator to delete the protected machine profile. The installed build is recommended; if a portable build registers the service, keep the extracted directory in place and reinstall the service after moving or deleting it.

<details>
<summary>Manual deployment and service commands</summary>

In the install directory that contains `CaCrRemote.exe` and all `.dll` files from the same build, open an administrator PowerShell and run what you need (install/repair creates or refreshes `cacrremote_session_helper.exe` beside the executable):

```powershell
.\CaCrRemote.exe --service-install
.\CaCrRemote.exe --service-start
.\CaCrRemote.exe --service-status
.\CaCrRemote.exe --service-ping
.\CaCrRemote.exe --service-sas
# Stop or remove the service
.\CaCrRemote.exe --service-stop
.\CaCrRemote.exe --service-uninstall
```

Without unattended mode the service runs on demand and exits once no CaCrRemote client process remains. To run it at boot and use it before sign-in, enable **Pre-sign-in access** above.

</details>

When a service or secure-desktop error appears, check `--service-status` first; ordinary desktop sessions are unaffected.

The optional data removal checkbox in the Windows uninstaller deletes the machine device ID and its local access password, trusted devices, and the current user's settings and connection history. Remote connection passwords saved in Windows Credential Manager may remain. After a clean uninstall, a fresh registration assigns a new device ID and password.

If your self-hosted server rejects the saved device ID, select **Reconnect** in the status bar. You can retry the saved ID or select **Register a new device ID**. After registration succeeds, the client saves the new ID and password assigned by that server. Controllers must use them for subsequent connections.

<a id="self-hosting"></a>

## Self-hosting

Host your own signaling and TURN services, then enter their connection details under **☰ → Settings → General → Self-Hosted Config**. Enable the same server configuration on both the controller and host.

- [Self-hosting guide](SELF_HOSTING_EN.md): current Compose deployment, client settings, certificate trust, and troubleshooting.
- The signaling server is deployed separately; this repository contains the native clients only.

<p align="center">
  <img src="images/desktop-self-hosted-en.png" width="720" alt="Self-hosted server settings" />
</p>
