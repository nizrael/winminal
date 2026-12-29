# Plan

Every step ends with tests and its own commit.

## Stage 1. Foundation — done

- [x] SSH core, sessions, terminal, saved connections, settings
- [x] Copying files and folders both ways with the clipboard
- [x] X11 forwarding
- [x] Building the `.exe` on Linux, tests against a live SSH server

## Stage 2. Checking the first build

- [x] On Windows: copying files and folders both ways
- [x] On Windows: memory use, 85 MB with two sessions
- [x] On Windows: saving the password
- [ ] On Windows: OpenSSH agent and Pageant
- [x] On Windows: dragging between screens with different scaling
- [x] On Windows: no GPU load when idle
- [x] Load of the server below the terminal
- [x] On Windows: transparency of the window
- [x] Less memory: own icon, memory returned after the start and when minimized
- [x] Automatic tests of login by key, `.ppk` and certificate
- [x] New interface: glass, sessions as icons on the left
- [x] Built-in X server
- [x] On Windows: Firefox from a server in the built-in X server
- [x] On Windows: speed of X11 windows with compression
- [x] On Windows: minimizing to the right screen
- [x] No blinking of the taskbar button after moving to another screen
- [x] Themes for the whole window, not only the terminal
- [x] Open sessions are remembered
- [x] On Windows: the new icon
- [ ] On Windows: sessions after a restart of Windows
- [ ] Fix what is found

## Local sessions

- [x] PowerShell (all installed versions), Command Prompt, WSL
- [x] Administrator rights in a separate window
- [x] On Windows: PowerShell, administrator window
- [ ] On Windows: WSL

## Stage 3. Port forwarding

- [ ] Local (`-L`), remote (`-R`), dynamic SOCKS (`-D`)
- [ ] Settings in the connection editor, visible state

## Stage 4. Connecting through others

- [ ] Jump host (ProxyJump)
- [ ] SOCKS5 and HTTP proxies
- [ ] SSH agent forwarding

## Stage 5. Convenience

- [ ] Search in the terminal history
- [ ] Choice of font and own colors
- [ ] Button for choosing the key file
- [x] Import of connections from PuTTY and WinSCP
- [ ] Session log to a file
- [ ] Pasting files inside `sudo`, empty folders when downloading

## Stage 6. Release

- [x] Publishing on GitHub, checking for and installing updates
- [x] Icon and version details in the `.exe`
- [ ] Installer, perhaps signing

## Undecided

Telnet, serial (COM port), Rlogin: only if really needed.
