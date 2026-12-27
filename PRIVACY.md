# How iDesk handles remote access

## Before you connect

Use iDesk only with permission. Check who is requesting access and why.
A person controlling your desktop can view information on the screen and act
with the permissions you grant. Disconnect if you are unsure.

## Server and device data

The client contacts the configured ID service to register and locate devices.
That service can receive device identifiers, public keys, network addresses and
connection timing. A relay carries session traffic when a direct route is unavailable.
Signing in, synchronizing an address book or using administrative features also
sends relevant account and device data to the configured API.

The source defaults to `idesk.snoss.cc`. Distributors and users can change the
deployment. Check [server settings](flutter/README.md#server-settings) before
connecting. Ask the operator of your actual deployment about access to server
logs, retention and deletion. These policies depend on the operator.

## Session permissions

Screen sharing can reveal all visible content, including notifications. Depending
on the permissions and features you enable, the other device may receive audio,
clipboard contents or files, and may control keyboard and pointer input.
On Android, enabling the accessibility service permits remote input. Review
system prompts before granting access. A participant may record what they see.

## On your device

Settings, identity keys, recent connections and logs may remain on the device.
Keep your access password and identity files private. To stop future unattended
access, disable it and change any password you shared. Close active sessions,
review background service settings and revoke unneeded permissions in your
operating system. Removing a local client does not delete server records.
