#!/bin/bash
# The first steps on a new Mac with a browser, as a reader of the public page wrote them down (mac-browser.txt).
#   bash mac-browser.sh KIT PICTURES      Built on eBPF-tracker's kit for the same question.
kit=$1 pictures=$2
name=rusta-pitest-v0.1.0-alpha.14-aarch64-apple-darwin
files=https://github.com/givtaj/rusta-pitest/releases/download/v0.1.0-alpha.14
mkdir -p "$pictures" ~/Downloads ~/safari
step() { printf '\n=== [%s] %s\n' "$(date +%T)" "$*"; }
run() { echo "\$ $*"; "$@"; local code=$?; [ "$code" = 0 ] || echo "(ended with $code)"; }
limit() { perl -e 'alarm shift; exec @ARGV' "$@"; }
marks() { for file in "$@"; do echo "marks on $(basename "$file"): $(xattr "$file" 2>&1 | tr '\n' ' ')"; done; }
# A picture of the screen, and the words on it.
screen() {
  limit 20 screencapture -x "$pictures/$1.png" || { echo "(no picture of the screen)"; return; }
  echo "--- words on the screen, $1"; limit 60 /tmp/words "$pictures/$1.png" 2>/dev/null; echo "---"
}
# A click on words that a picture of the screen shows: press PICTURE WORDS SECONDS
press() { limit 60 /tmp/words "$pictures/$1.png" "$2" click 2>/dev/null; sleep "$3"; }
# Runs a line in the Mac's own Terminal, as a person does. What it prints goes to a file too.
in_terminal() {
  rm -f /tmp/line.out
  printf '#!/bin/zsh\ncd "%s"\n{ %s; echo "ended with $?"; } >/tmp/line.out 2>&1\n' "$PWD" "$1" >/tmp/line.command
  chmod +x /tmp/line.command
  echo "in Terminal: $1"
  open -a Terminal /tmp/line.command
  for _ in $(seq 20); do sleep 2; grep -qs '^ended with' /tmp/line.out && break; done
  cat /tmp/line.out >>"$pictures/terminal.txt"
  echo "--- it printed"
  if [ "$(wc -l </tmp/line.out)" -gt 45 ]; then head -20 /tmp/line.out; echo "..."; tail -1 /tmp/line.out; else cat /tmp/line.out; fi
  echo "---"
}

# What the part of macOS that checks programs wrote since a time: wrote WHAT TIME
wrote() {
  echo "--- macOS on $1"
  limit 100 log show --start "$2" --info --style compact --predicate 'process == "syspolicyd" || sender == "AppleSystemPolicy"' 2>/dev/null |
    grep -E 'GK |assess|rompt|quarantine|Gatekeeper|olicy (scan|eval)|not allow|override' | cut -c1-260 | head -25
  echo "---"
}

# Steps 14 to 22, in the unpacked folder.
start_it() {
  marks rusta-pitest
  step "14. The program in Terminal"
  from=$(date '+%F %T'); in_terminal "./rusta-pitest --version"
  screen terminal; wrote "the start in Terminal" "$from"
  step "14 again, with a double click on the program"
  from=$(date '+%F %T'); limit 120 open ./rusta-pitest & opening=$!
  sleep 15; screen double-click; wrote "the double click" "$from"
  press double-click Done 5
  wait "$opening"; echo "(the double click ended with $?)"
  step "16. System Settings, Privacy & Security"
  open "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Security"; sleep 15
  screen settings; press settings "Open Anyway" 10
  screen settings-after-the-click
  osascript -e 'tell application "System Events" to key code 53' 2>&1; sleep 2; killall "System Settings" 2>/dev/null
  step "19 to 22. The other lines in Terminal"
  in_terminal "./rusta-pitest --help"
  in_terminal "./rusta-pitest demo"
  in_terminal "./rusta-pitest demo --expect-status 204"
}

step "The machine"
echo "macOS $(sw_vers -productVersion), $(uname -m), Safari $(defaults read /Applications/Safari.app/Contents/Info CFBundleShortVersionString 2>&1)"
echo "Gatekeeper: $(spctl --status 2>&1)"
echo "$(csrutil status 2>&1 | head -1)"; sysctl -a 2>/dev/null | grep -i 'mac\.asp' | head -8
sudo tccutil reset DeveloperTool # a new Mac trusts no terminal more than others
swiftc "$kit/words.swift" -o /tmp/words || exit 1

begin=$(date +%s)
step "4 to 6. The two files with Safari"
open -a Safari "$files/$name.tar.gz"; sleep 12
screen safari-archive; press safari-archive Allow 25
screen safari-archive-allowed
open -a Safari "$files/SHA256SUMS"; sleep 10
screen safari-sums; press safari-sums Allow 10
run ls -l ~/Downloads
marks ~/Downloads/*

step "8 to 11. The digest"
cd ~/Downloads || exit 1
run shasum -a 256 "$name.tar.gz"
run cat SHA256SUMS
step "12. A double click on the archive"
archive=$(ls -d "$name".tar* 2>/dev/null | head -1)
if [ -n "$archive" ]; then echo "double click on $archive"; open "$archive"; sleep 12; else echo "RESULT: Safari left no archive"; fi
run ls -l
if cd "$name" 2>/dev/null; then start_it; else echo "RESULT: Safari left no folder, so its steps 13 to 22 run on the download with Chrome"; fi
echo "RESULT with Safari, from the first click to here: $(($(date +%s) - begin)) s"

step "1 to 5 again in Chrome, with the clicks from the README on"
mv ~/Downloads/* ~/safari/
window=1 python3 "$kit/browser.py" "$pictures" open=https://github.com/givtaj/rusta-pitest "click=alpha.10 or later archive" \
  "click=GitHub Releases" scroll=Assets "unfold=Assets|$name.tar.gz" "click=$name.tar.gz" "click=SHA256SUMS" wait=8
run ls -l ~/Downloads
marks ~/Downloads/*
cd ~/Downloads && run shasum -a 256 "$name.tar.gz"
run tar -xzf "$name.tar.gz"
marks "$name/rusta-pitest"
[ -s "$pictures/terminal.txt" ] || { cd "$name" && start_it; }
for line in "PASS — GET /health returned 200 (expected 200)" "FAIL — GET /health returned 200 (expected 204)" "ended with 1"; do
  grep -qF -- "$line" "$pictures/terminal.txt" && echo "RESULT: came: $line" || echo "RESULT: DID NOT COME: $line"
done

exit 0
