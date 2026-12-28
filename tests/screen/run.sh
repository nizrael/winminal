#!/bin/bash
# Usage: run.sh <output dir>. Drives the Linux build on a virtual screen.
set -e
root=$(cd "$(dirname "$0")/../.." && pwd); out=$1; mkdir -p "$out"
timeout 60 docker run --rm -i --user "$(id -u):$(id -g)" -e HOME=/tmp -e LC_ALL=C.UTF-8 -e XDG_CONFIG_HOME=/tmp/cfg \
  --network container:winminal-test-sshd -v "$root/target/debug/winminal:/winminal:ro" -v "$out:/out" winminal-screen bash -s <<'IN'
mkdir -p /tmp/cfg/Winminal /tmp/.X11-unix
cat > /tmp/cfg/Winminal/winminal.json <<J
{"connections":[{"name":"Test server","host":"127.0.0.1","port":22,"user":"test"},{"name":"","host":"192.168.0.10","port":22,"user":"admin"}]}
J
Xvfb :9 -screen 0 1100x720x24 >/dev/null 2>&1 & export DISPLAY=:9; sleep 1
openbox >/dev/null 2>&1 & sleep .3
/winminal > /out/app.log 2>&1 & app=$!
shot() { import -window root /out/$1.png; }
xt() { xdotool "$@"; sleep .4; }
sleep 2; id=$(xdotool search --name Winminal | tail -1)
xt windowactivate $id windowmove $id 0 0 windowsize $id 1090 690; shot 1-home
xt mousemove 550 210 click 1; sleep 1; shot 2-hostkey
xt mousemove 370 425 click 1; sleep 1; shot 3-password
xt type test; xt key Return; sleep 1.5
xt type 'mkdir -p ~/src; printf hello > ~/report.txt; ls -la --color /etc | head -20; ls --color'; xt key Return; sleep 1; shot 4-terminal
# Paste a file from the "Explorer" clipboard.
printf 'from desktop' > /tmp/новый.txt; printf 'file:///tmp/%%D0%%BD%%D0%%BE%%D0%%B2%%D1%%8B%%D0%%B9.txt' | xclip -selection clipboard -t text/uri-list
xt type 'cd ~/src'; xt key Return; xt key ctrl+shift+v; sleep 1; xt type 'clear; ls; cat *.txt; echo; cd; ls -1 report.txt'; xt key Return; sleep .5; shot 5-uploaded
# Select the file name on the last output line, then copy it as a file.
xt mousemove 120 76 click --repeat 2 --delay 60 1; xt key ctrl+shift+c; sleep 1; shot 6-copied
xclip -selection clipboard -o -t text/uri-list > /out/clip.txt 2>&1; f=$(sed 's#^file://##' /out/clip.txt | tr -d '\r' | head -1); { echo; cat "$f"; } >> /out/clip.txt 2>&1
xt keydown shift click 3 keyup shift; shot 7-menu
xt key Escape; xt mousemove 48 668 click 1; shot 8-settings; xt key Escape
xt mousemove 48 62 click 1; xt mousemove 803 197 click 1; shot 9-editor; xt key Escape
# The close button of the session icon.
xt mousemove 48 120; xt mousemove 69 101; shot 10-close; xt click 1; shot 11-closed
t0=$(awk '{print $14+$15}' /proc/$app/stat); sleep 5; t1=$(awk '{print $14+$15}' /proc/$app/stat)
echo "idle cpu ticks in 5s: $((t1-t0))"; grep -E 'VmRSS|RssAnon' /proc/$app/status
kill $app
IN
