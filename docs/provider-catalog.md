# Provider Catalog

One descriptor per provider, and a registry that accepts user-defined
providers without a code change. Foundation slice of
[#398](https://github.com/aicodeking/pandacode/issues/398) (part of the
[#393](https://github.com/aicodeking/pandacode/issues/393) epic).

## What this adds

`src-tauri/src/providers_catalog.rs` — a standalone module:

- **`ProviderDescriptor`** — the whole provider in one struct: `id`, `label`,
  `source` (`built_in` / `user` / `imported`), `transport`, `binary`,
  `environment`, `models`, `capabilities` and `prompt_framing`.
- **`Transport`** — `acp` (argv arrays, never a shell string), `http`
  (OpenAI / Anthropic / Gemini-compatible base URL) and `protocol` (the five
  built-in parsers that exist today: Claude stream-json, Codex app-server,
  Pi, Muse, ZCode).
- **`ProviderRegistry`** — every built-in (the 21-entry roster mirrored from
  `providers::PROVIDERS`), typed `get(id)` lookup that replaces string
  matches, and `register_custom` / `remove_custom` / `duplicate_as_custom`.
- **`.pandaprovider.json` export/import** — `export_json` serializes one
  descriptor for sharing; `import_json` forces `source = imported`, validates
  every field and refuses credential-shaped values. Importing never enables
  anything; enablement stays a Settings decision.

## Safety

- Commands are argv arrays; shell metacharacters (`; | & $ \` < >`, control
  characters) are rejected at registration.
- Descriptors carry environment variable **names only**. Values stay in
  `secret_store.rs`; `reject_secret_like` scans every string field for
  credential shapes (`sk-`, `Bearer `, PEM headers, `ghp_`) and refuses them.
- Built-ins are read-only; "Duplicate as custom" copies one under a new id as
  an editable `user` descriptor. Removing a custom provider only hides it.
- Bounded input: ids ≤ 32 chars, labels ≤ 64, models ≤ 512, env vars ≤ 32,
  descriptor files ≤ 256 KiB.

## Built-in descriptors

The roster is copied from `providers::PROVIDERS` in order, so the catalog and
the launcher cannot drift. Transport classification follows today's code: the
shared ACP path in `providers/acp.rs` (kimi, opencode, deepseek, commandcode,
antigravity, grok, cline, kilo, devin, cursor, hermes, github-copilot), the
Claude stream-json family (claude, glm, mimo, alibaba) and the dedicated
parsers (codex, pi/omp, muse, zcode). Environment variable names
(`ZAI_API_KEY`, `MIMO_API_KEY`, `ALIBABA_TOKEN_PLAN_API_KEY`,
`DEEPSEEK_API_KEY`, `COMMAND_CODE_API_KEY`) come from `provider_settings.rs`;
npm install hints for codex/claude/opencode/pi/cline/kilo from
`providers/launch.rs`. Capabilities default to the conservative set; the
per-provider migration refines them from recorded frames.

## Migration (per the issue)

1. This registry lands first; nothing reads it yet, so behaviour is
   byte-identical. The one-line `pub mod` declaration in `lib.rs` lands with
   the first wiring slice (a follow-up commit on this branch) so CI compiles
   the module and its tests from then on.
2. Follow-up slices replace the `"kimi" | "opencode" | "antigravity"`-style
   matches in `providers.rs`/`acp.rs` and the allowlists in `storage/`,
   `overlay.rs`, `architect*`, `terminal.rs`, `slash_commands*` and
   `provider_settings.rs` with registry reads — one provider at a time.
3. The Settings wizard (Settings → Providers → Add provider) and the
   `custom_providers` table follow the same slice plan.

## Tests

The module ships with 8 unit tests: the roster matches `PROVIDERS` exactly
(size, order, uniqueness, validation), typed unknown-id errors, custom
registration and lookup, duplicate refusal (custom and built-in),
slug/label/argv validation, base-URL and credential-shape refusal,
duplicate-as-custom plus removal, and export/import round-trips with the
forced `imported` source. They compile and pass standalone (rustc 1.100,
edition 2021, serde 1.0) and run under `cargo test --lib providers_catalog`
once the wiring line lands.
