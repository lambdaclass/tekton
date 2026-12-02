# Project notes for Claude

## Running commands on the servers

- The NixOS servers don't have `jq` on the PATH. It's only an input to the
  `preview` script and installed inside agent and preview containers, not on
  the host itself. When a command over `ssh` needs to parse JSON, run `jq`
  locally on the output (`ssh root@<server> '...' | jq ...`), or wrap it on
  the server with `nix-shell -p jq --run '...'`.
