#!/bin/bash
# The first steps on a new Mac in its Terminal, as a reader of the public page wrote them down.
#   bash mac.sh KIT WAY      WAY: mac-curl, mac-source or mac-cargo-install
kit=$1 way=$2
# GitHub's Mac has Rust. A new Mac has none.
for tool in rustup cargo rustc; do while p=$(command -v $tool); do sudo rm -f "$p"; hash -r; done; done
rm -rf ~/.cargo ~/.rustup; sed -i '' '/\.cargo/d' ~/.zshenv ~/.zprofile ~/.profile ~/.bash_profile ~/.bashrc 2>/dev/null
mkdir -p ~/"$way" && cd ~/"$way" || exit 1
clean() { env -i HOME="$HOME" USER="$USER" LOGNAME="$USER" SHELL=/bin/zsh PATH=/usr/bin:/bin:/usr/sbin:/sbin "$@"; }
echo "=== the machine: macOS $(sw_vers -productVersion), $(uname -m), $(sysctl -n hw.ncpu) cores; before the first line it has"
for tool in curl git cc cargo docker; do printf '%s: %s\n' $tool "$(clean zsh -lc "command -v $tool" || echo none)"; done
echo "Apple's command line tools: $(xcode-select -p 2>&1)"
clean python3 "$kit/type.py" "$kit/$way.txt" "$RUNNER_TEMP/$way.raw" zsh -il
