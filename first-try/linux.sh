#!/bin/bash
# The first steps on a new PC with Ubuntu 24.04, as a reader of the public page wrote them down.
#   bash linux.sh KIT WAY      WAY: linux, linux-docker, linux-source or linux-cargo-install
kit=$1 way=$2 raw=$RUNNER_TEMP/$2.raw
has() { for tool in wget curl git cc make cargo docker python3; do printf '%s: %s\n' "$tool" "$(command -v $tool || echo none)"; done; }
new_user='useradd -m -s /bin/bash stranger && echo "stranger ALL=(ALL) NOPASSWD:ALL" >/etc/sudoers.d/stranger'
if [ "$way" = linux-docker ]; then
  # GitHub's machine has a Docker, and its user may use it without sudo. A new Ubuntu has neither.
  sudo apt-get purge -y 'docker*' 'containerd*' >/dev/null 2>&1
  sudo rm -rf /var/lib/docker /var/lib/containerd /etc/docker
  sudo bash -c "$new_user"
  echo "=== the machine: $(. /etc/os-release; echo "$PRETTY_NAME"), $(uname -m); before the first line it has"; has
  python3 "$kit/type.py" "$kit/$way.txt" "$raw" sudo -iu stranger
else
  # GitHub's machine has Rust, git, curl and a compiler. A new Ubuntu has none of them, so the lines go into
  # Ubuntu's own empty image, with the three things of the desktop that it lacks: sudo, wget and certificates.
  docker run -d --name pc ubuntu:24.04 sleep infinity >/dev/null || exit 1
  docker exec -e DEBIAN_FRONTEND=noninteractive pc bash -c "{ apt-get update && apt-get install -y sudo wget ca-certificates tzdata; } >/dev/null 2>&1; rm -rf /var/lib/apt/lists/*; $new_user"
  echo "=== the machine: Ubuntu's image $(docker exec pc bash -c '. /etc/os-release; echo "$PRETTY_NAME"'), $(uname -m), $(nproc) cores; before the first line it has"
  docker exec pc bash -c "$(declare -f has); has"
  python3 "$kit/type.py" "$kit/$way.txt" "$raw" docker exec -it pc sudo -iu stranger
fi
