# Loop Reasoning (LR-0.1)

Hybrid state-evolution reasoning: the model proposes, the controller decides,
the executor observes, the verifier evaluates, the state engine commits.
Phase 1 (core prototype) of
[#404](https://github.com/aicodeking/pandacode/issues/404) (part of the
[#393](https://github.com/aicodeking/pandacode/issues/393) epic), per the
LR-0.1 specification in the issue.

## What this adds

`src-tauri/src/loop_reasoning.rs` — a standalone, provider-agnostic module.
It does not store private chain-of-thought; it keeps structured, inspectable
state.

- **Task contract** (`TaskContract`): goal, acceptance criteria, budgets
  (max 12 iterations / 30 model calls / 3 branches / repeat limit 2 — the
  spec's prototype defaults), `require_test_verification`. Validated before
  any run.
- **Reasoning state** (`ReasoningState`): the nine components of spec 3.2 —
  goal (per-criterion progress), knowledge, hypotheses, evidence, uncertainty
  (questions), dependencies, execution, artifacts and resources — in one
  versioned struct. Every commit bumps `version`; a rejected proposal leaves
  the whole struct untouched.
- **Model interface** (`ReasoningModel`): the bounded `StateProjection` goes
  in, one untrusted `Proposal` comes out (spec 3.3, 10). Providers implement
  the trait through their own adapters; the loop never sees a provider's
  private reasoning format.
- **Hybrid controller** (`Controller::evaluate`): budgets, proposal
  idempotency (spec 9), provenance — every new knowledge item must cite
  resolvable evidence, so an unsupported model claim can never become the
  record — bounded branching (spec 6), the repeated-operation limit
  (spec 7), evidence integrity (a model-generated observation can never be
  marked Verified; verification needs a tool, test, user or repository
  origin with a source reference), question and artifact sanity. The model
  proposes; the controller decides.
- **Transition engine** (`Controller::commit`): referential integrity first,
  then an atomic apply — evidence, hypotheses, knowledge, artifacts,
  dependencies, status moves, question resolutions, the execution record and
  the budget tick — followed by a version bump and the event log entries.
- **Evidence statuses** (spec 3.6): `provisional`, `verified`,
  `contradicted`, `superseded`, `unresolved`, each observation carrying
  origin, timestamp, source reference and the criterion it speaks to.
- **Termination protocol** (spec 8): `evaluate_termination` returns VERIFIED
  only when every acceptance criterion has verified, non-model evidence — a
  model's completion claim alone never terminates. Budget exhaustion is
  BUDGET_EXHAUSTED (or VERIFIED if the work already passed verification); a
  pending REQUEST_INPUT is NEEDS_INPUT.
- **One iteration** (`advance`): stages A–G of the hybrid protocol —
  project, propose, evaluate, execute via the `OperationExecutor` trait,
  collect observations, commit, evaluate termination.
- **Event log** (spec 9): the vocabulary from the spec with a version-chain
  replay check (`replay`); SQLite persistence is Phase 4.

## Deliberately deferred

Per the issue's roadmap: hypothesis branching with isolated branch state,
evaluation and merging (Phase 3), event persistence, checkpointing and
recovery (Phase 4), and integration with the Provider Adapter Harness,
Memory Fabric, OriginFold, Context Relay and Provider Catalog through
explicit interfaces (Phase 5). Nothing here needs those to run; the canonical
task state stays independent of memory and folding. The one-line `pub mod`
declaration in `lib.rs` lands with the first wiring slice so CI compiles the
module and its tests from then on.

## Tests

The module ships with 12 unit tests: contract validation, the
unsupported-claim rejection with the state proven untouched, supported claims
committing with a version bump and a replayable event chain, model-generated
evidence refused for verification while a test origin verifies, the done-gate
(one unverified criterion keeps the task open; verified evidence on every
criterion ends it VERIFIED), budget exhaustion, the repeated-operation limit
and the branch cap, duplicate-proposal refusal, unknown references, bounded
artifact paths, the bounded projection, event-chain replay validation, a full
A–G iteration ending in VERIFIED through executor observations, and a model
failure leaving the state untouched. They compile and pass standalone
(rustc 1.100, edition 2021, serde 1.0) and run under
`cargo test --lib loop_reasoning` once the wiring line lands.
