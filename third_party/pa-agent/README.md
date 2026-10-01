# pa-agent (vendored)

The agent loop of [prime-agent](https://github.com/PrimeIntellect-ai/prime-agent) (MIT,
Copyright (c) 2025-2026 Prime Intellect Ltd., see `LICENSE`), used by OctoAgent as its agent
engine since 0.1.8 (decision 2026-10-01). `oa-agent` builds OctoAgent's office policy on top of
it: approvals, guards, compaction and the untrusted-content envelope hang on the loop's hooks.

Source: `crates/pa-agent` at commit `5784abc2aef523a78d5a8850a0c0be89883388b2`. Local changes are
listed in `PATCHES.md`; keep them small so upstream fixes can be merged by hand.
