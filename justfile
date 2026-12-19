dev:
  bun run dev
format:
  bun run format
install:
  bun install
build:
  bun run build
run:
  bun run .output/server/index.mjs

# Build and load both Docker images in side-by-side Zellij panes when available.
build-all:
  #!/usr/bin/env bash
  set -euo pipefail
  if [[ ! -t 0 || ! -t 1 ]] || ! command -v zellij >/dev/null; then
    exec just build-all-plain
  fi
  layout="$PWD/build-all.kdl"
  if [[ -n "${ZELLIJ_SESSION_NAME:-}" ]]; then
    exec zellij --session "$ZELLIJ_SESSION_NAME" action new-tab --layout "$layout" --cwd "$PWD"
  fi
  exec zellij --layout "$layout"

# Build and load both Docker images in parallel in the current terminal.
[parallel]
build-all-plain: build-api build-frontend

# Build and load the API Docker image.
build-api: (_build-and-load "rust/api-server" "registry.gitlab.com/resubaka/bitcraft-crafting/api:live")

# Build and load the frontend Docker image.
build-frontend: (_build-and-load "frontend" "registry.gitlab.com/resubaka/bitcraft-crafting:live")

[private]
_build-and-load context image:
  #!/usr/bin/env bash
  set -euo pipefail
  docker build --pull "{{context}}" -t "{{image}}"
  docker save "{{image}}" | ssh factorio@ts3.resubaka.dev docker load
