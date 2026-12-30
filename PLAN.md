# Plan

Every step ends with tests and its own commit. The current version is on the
[Releases](https://github.com/nizrael/winminal/releases) page.

## Done

**Core**
- [x] SSH sessions, terminal, saved connections, settings
- [x] Copying files and folders both ways with the clipboard
- [x] File manager with two panels, viewer for large files, text editor, `sudo` where it is needed
- [x] Several small files are copied at once
- [x] Login by password, key, `.ppk`, certificate and agent
- [x] Import of connections from PuTTY and WinSCP
- [x] Compression of the traffic
- [x] Optional master password, locked after a time without use; optionally with the TPM
- [x] Saved passwords are bound to their server
- [x] Load of the server below the terminal
- [x] Port forwarding: local (`-L`), remote (`-R`), SOCKS proxy (`-D`), changed in open sessions too

**Windows of Linux programs**
- [x] X11 forwarding, built-in X server
- [x] They close together with the session

**Local sessions**
- [x] PowerShell (all installed versions), Command Prompt, WSL
- [x] Administrator rights in a separate window

**Interface**
- [x] Glass, sessions as icons on the left, transparency
- [x] Themes for the whole window, title bar included
- [x] Open sessions are remembered
- [x] Several monitors with different scaling: dragging, minimizing to the right taskbar
- [x] Less memory: returned after the start and when minimized

**Releases**
- [x] Building the `.exe` on Linux, tests against a live SSH server
- [x] Publishing on GitHub, signed updates
- [x] Icon and version details in the `.exe`

## Not checked on real Windows yet

- [ ] OpenSSH agent and Pageant
- [ ] WSL
- [ ] File manager: recycle bin, dragging from Explorer, pasting into Explorer
- [ ] Own title bar: layouts at the maximize button, moving between screens
- [ ] Sessions after Windows has restarted the computer for an update

## Later

**Connecting through others**
- [ ] Jump host (ProxyJump)
- [ ] SOCKS5 and HTTP proxies
- [ ] SSH agent forwarding
- [ ] SSH keys that are made in the TPM and can't be copied

**Files**
- [ ] Pasting files into the terminal inside `sudo` (the file manager can do it)
- [ ] Empty folders when downloading through the clipboard
- [ ] Editor that prepares only the visible lines, as the viewer does: less memory, larger files
- [ ] Editing files in other encodings than UTF-8

**Convenience**
- [ ] Search in the terminal history
- [ ] Choice of font and own colors
- [ ] Button for choosing the key file
- [ ] Session log to a file

**Releases**
- [ ] Installer, perhaps signing with a Windows certificate

## Undecided

- Telnet, serial (COM port), Rlogin: only if really needed
- Importing passwords from WinSCP
