# iDesk

Open a successful [Quick Build](https://github.com/OEM-OSS/iDesk/actions/workflows/quick-win-android.yml)
run for the Windows x64 and Android arm64 downloads.
Read the [privacy information](../PRIVACY.md) before sharing a screen or connecting
to a server. Only accept remote access requests from people you trust.

## Server settings

In **Settings**, open **ID/Relay Server**. Enter the ID server, relay server,
API URL and public key supplied by the administrator of your deployment.
Use HTTPS for the API. Check the public key with the administrator before
saving. Never enter a server private key here.

Both clients need to use the same ID service for a connection by ID.
If the settings are locked, contact the person who manages your deployment.

## Linux screen sharing

Wayland screen sharing depends on your desktop session. If iDesk offers DRM
screen capture, review the prompt before enabling it. If unattended access
is unavailable, try an X11 session. The login screen can use Wayland even
when the desktop uses X11. Ask your administrator to check the display
manager separately if the login screen is unavailable.

Other programs on the remote computer may be able to read keystrokes,
including passwords. Enable keyboard input only on a computer you trust.

## macOS permissions

Use **Configure** on the iDesk home screen to open the relevant system
settings. In **Privacy & Security**, review each permission for iDesk.
Screen recording lets a remote user see the display. Accessibility permits
remote control. Input Monitoring lets iDesk receive keyboard input.
Grant only the permissions you need and reopen iDesk if macOS requests it.
