# Plan

Every step ends with tests and its own commit. The current version is on the
[Releases](https://github.com/nizrael/winminal/releases) page.

## Done

**Core**
- [x] SSH sessions, terminal, saved connections, settings
- [x] Copying files and folders both ways with the clipboard
- [x] Login by password, key, `.ppk`, certificate and agent
- [x] Import of connections from PuTTY and WinSCP
- [x] Compression of the traffic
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
- [x] Themes for the whole window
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
- [ ] Own title bar: layouts at the maximize button, moving between screens
- [ ] Sessions after Windows has restarted the computer for an update

## Next: master password

- [ ] Optional: off by default, passwords are then encrypted by Windows as now
- [ ] When on: asked once after the start, passwords can't be read without it
- [ ] Setting, changing and removing it; what to do when it is forgotten

## Later

**Connecting through others**
- [ ] Jump host (ProxyJump)
- [ ] SOCKS5 and HTTP proxies
- [ ] SSH agent forwarding

**Files**
- [ ] Faster copying of many small files
- [ ] Pasting files inside `sudo`
- [ ] Empty folders when downloading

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
