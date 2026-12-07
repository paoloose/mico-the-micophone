# Agent notes

Read `README.md` (what Mico is, architecture) and `docs/development.md` (checks, tests,
debugging). Effects and plugins: `docs/plugins.md`. What is next: `docs/todo.md`. `reports/` is pre-implementation research,
not a spec: the code wins.

The gate is `sh scripts/check.sh`. Beyond what it enforces:

- **The user's real audio session is theirs.** Run audio tests on the private PipeWire stack
  (`mico-testkit::AudioStack`). Touch the real session only when asked, and restore it after
  (settings, effects, stopped daemon). Never restart PipeWire or WirePlumber.
- **Do not install system packages without saying so.** apt may upgrade the running sound
  server along with `-dev` packages; report what changed.
- **Commits**: one per meaningful step, no `Co-Authored-By` trailers.
- **Verify by running**, not by reading, always verify the executable in debug mode, and screenshot UI changes (`docs/development.md#debugging`).
