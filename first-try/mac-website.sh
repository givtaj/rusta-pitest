#!/bin/bash
# The website's one command on a new Mac, typed in one line where the page breaks it over several, and then a double click
# on the program that it brought.
#   bash mac-website.sh KIT PICTURES
kit=$1 pictures=$2
bash "$kit/mac.sh" "$kit" mac-website
cd ~/mac-website/rusta-pitest-v0.1.0-alpha.14-aarch64-apple-darwin || exit 0
for file in ../*.tar.gz rusta-pitest; do echo "marks on $(basename "$file"): $(xattr "$file" | tr '\n' ' ')"; done
swiftc "$kit/words.swift" -o "$RUNNER_TEMP/words"
open ./rusta-pitest; echo "(the double click on the program ended with $?)"
sleep 12; screencapture -x "$pictures/double-click-after-curl.png"
"$RUNNER_TEMP/words" "$pictures/double-click-after-curl.png"
exit 0
