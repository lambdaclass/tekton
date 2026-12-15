# Test fixtures

`github_app_test_key.pem` and `github_app_test_key.pub.pem` are a throwaway RSA key pair,
generated only for the `github_app` unit tests, which sign and verify App JWTs against a
mock GitHub. The key is not, and must never be, registered on a real GitHub App.

`agent-streams/` holds real stdout of the maki and omp agent CLIs (`runtime.rs`), recorded
on a staging agent container against a self-hosted Qwen endpoint for a tiny Python task:

- `maki.jsonl`: `maki --print --output-format stream-json --verbose`, verbatim.
- `omp.jsonl`: `omp -p --mode json`, cut down to the events `runtime::PiAdapter` reads
  (`session`, `message_end`, `agent_end`), with tool results' `details` and `agent_end`'s
  repeated `messages` dropped. Each kept event is otherwise as omp wrote it.

pi's were recorded from pi 1.9.0 with the command `runtime::agent_command` builds, against a
mock endpoint that asks for one `write` and one `bash` call, and cut down the same way:

- `pi.jsonl`: a run that finishes.
- `pi-failed.jsonl`: a run whose key the endpoint refuses. pi exits 0.
