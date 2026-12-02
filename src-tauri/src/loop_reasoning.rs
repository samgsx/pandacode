//! Loop Reasoning (LR-0.1): hybrid state-evolution reasoning.
//!
//! Phase 1 (core prototype) of issue #404 (part of the #393 epic), per the
//! LR-0.1 specification in the issue. The model proposes operations and state
//! deltas; a deterministic controller validates them, enforces budgets and
//! commits each transition. The conversation transcript stays a view — this
//! module owns the canonical, versioned, provider-agnostic task state. It does
//! not store private chain-of-thought, only structured, inspectable state.
//!
//! Implemented here: the Task Contract Layer (spec 3.1), the Reasoning State
//! Engine with its nine components (spec 3.2), the Model Proposal interface
//! (spec 3.3, 10), the Hybrid Controller's policies (spec 3.4, 11), the State
//! Transition Engine with atomic commits and version bumps (spec 3.7), the
//! evidence statuses with the rule that a model claim alone never becomes
//! verified fact (spec 3.6, 8), the bounded [`StateProjection`] (spec 4 stage
//! A), and the event vocabulary with a version-chain replay check (spec 9).
//! Deferred per the roadmap: hypothesis branching with isolated branch state
//! and merging (Phase 3), SQLite event persistence and recovery (Phase 4),
//! and integration with the harness, Memory Fabric, OriginFold, Context Relay
//! and Provider Catalog through explicit interfaces (Phase 5). Nothing here
//! needs those to run.

use serde::{Deserialize, Serialize};

/// The nine reasoning operations of spec 3.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    /// Discover missing information.
    Explore,
    /// Generate candidate explanations.
    Hypothesize,
    /// Investigate existing candidates.
    Analyze,
    /// Test a hypothesis.
    Experiment,
    /// Perform an approved action.
    Execute,
    /// Evaluate alternatives.
    Compare,
    /// Consolidate supported findings.
    Synthesize,
    /// Check acceptance criteria.
    Verify,
    /// Request missing user information.
    RequestInput,
}

/// Resource budgets from the task contract (spec 3.1) — the spec's prototype
/// defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Constraints {
    /// Maximum reasoning iterations (12).
    pub max_iterations: u32,
    /// Maximum model calls (30).
    pub max_model_calls: u32,
    /// Maximum concurrent hypotheses (3) — bounded branching, spec 6.
    pub max_branches: u32,
    /// Consecutive iterations of one operation before the controller refuses
    /// to repeat it (2), spec 7.
    pub repeated_operation_limit: u32,
    /// VERIFIED additionally refuses model-origin evidence.
    pub require_test_verification: bool,
}

impl Default for Constraints {
    fn default() -> Self {
        Self {
            max_iterations: 12,
            max_model_calls: 30,
            max_branches: 3,
            repeated_operation_limit: 2,
            require_test_verification: true,
        }
    }
}

/// The structured task definition the controller evaluates against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContract {
    /// Stable task id.
    pub task_id: String,
    /// The objective in one sentence.
    pub goal: String,
    /// Independent, checkable completion criteria.
    pub acceptance_criteria: Vec<String>,
    /// Resource budgets and policy switches.
    pub constraints: Constraints,
}

impl TaskContract {
    /// Validates the contract: a goal, at least one criterion, positive
    /// budgets within sane bounds.
    pub fn validate(&self) -> Result<(), LrError> {
        if self.task_id.trim().is_empty() {
            return Err(LrError::InvalidContract("task_id is empty".into()));
        }
        if self.task_id.len() > 128 || self.goal.len() > 4096 {
            return Err(LrError::InvalidContract("task_id or goal exceeds its cap".into()));
        }
        if self.goal.trim().is_empty() {
            return Err(LrError::InvalidContract("goal is empty".into()));
        }
        if self.acceptance_criteria.is_empty() {
            return Err(LrError::InvalidContract(
                "at least one acceptance criterion is required".into(),
            ));
        }
        if self.acceptance_criteria.len() > 64 {
            return Err(LrError::InvalidContract("at most 64 acceptance criteria".into()));
        }
        let c = &self.constraints;
        if c.max_iterations == 0 || c.max_model_calls == 0 || c.max_branches == 0 {
            return Err(LrError::InvalidContract("budgets must be positive".into()));
        }
        if c.max_iterations > 10_000 || c.max_model_calls > 100_000 || c.max_branches > 64 {
            return Err(LrError::InvalidContract("budgets exceed sane bounds".into()));
        }
        Ok(())
    }
}

/// Where an observation came from. Verification depends on this: only
/// non-model origins can verify (spec 11: model proposals are untrusted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceOrigin {
    /// The model's own output — never sufficient for VERIFIED on its own.
    Model,
    /// A tool run.
    Tool,
    /// A test run.
    Test,
    /// The user said so.
    User,
    /// Read from the repository (files, git).
    Repository,
}

/// Evidence statuses of spec 3.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    /// Observed, not yet checked.
    Provisional,
    /// Independently confirmed.
    Verified,
    /// Contradicted by later evidence.
    Contradicted,
    /// Replaced by a newer observation.
    Superseded,
    /// Checked, result inconclusive.
    Unresolved,
}

/// One observation with provenance (id, origin, timestamp, source, status,
/// hypothesis relationships — spec 3.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// Stable evidence id (`e1`, `e2`, …).
    pub id: String,
    /// Where it came from.
    pub origin: EvidenceOrigin,
    /// Recorded timestamp (caller-supplied, unix seconds).
    pub recorded_at: u64,
    /// Source reference: a command, a file, a test name — never empty for a
    /// non-model origin.
    pub source_ref: String,
    /// Which acceptance criterion this evidence speaks to, if any.
    pub verifies_criterion: Option<usize>,
    /// Current verification status.
    pub status: EvidenceStatus,
    /// Hypotheses this evidence bears on.
    pub relates_to: Vec<String>,
}

/// An established fact. Provenance is mandatory: a knowledge item cites the
/// evidence that backs it, so an unsupported model claim cannot become the
/// record (spec 3.2, 11.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Knowledge {
    /// Stable knowledge id (`k1`, …).
    pub id: String,
    /// The claim, concise.
    pub claim: String,
    /// Evidence ids backing the claim; must be non-empty and resolvable.
    pub evidence_ids: Vec<String>,
}

/// One competing explanation (spec 6, bounded branching).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hypothesis {
    /// Stable hypothesis id (`h1`, …).
    pub id: String,
    /// The explanation.
    pub statement: String,
    /// Current standing.
    pub status: HypothesisStatus,
}

/// Hypothesis standing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HypothesisStatus {
    /// Still being explored.
    Active,
    /// Evidence supports it.
    Supported,
    /// Evidence contradicts it.
    Rejected,
    /// Merged into another hypothesis.
    Merged,
}

/// An unresolved question (uncertainty state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Stable question id (`q1`, …).
    pub id: String,
    /// What is unknown.
    pub text: String,
    /// Whether it has been answered.
    pub resolved: bool,
}

/// A relationship between two decisions or knowledge items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    /// The depending item's id.
    pub from: String,
    /// The item it depends on.
    pub to: String,
}

/// One executed operation (execution state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRecord {
    /// Stable action id (`a1`, …).
    pub id: String,
    /// Which operation ran.
    pub operation: OperationKind,
    /// The proposal it came from, for traceability.
    pub proposal_id: String,
    /// When it ran.
    pub at: u64,
}

/// A generated file or output (artifact state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// Relative path or output id.
    pub path: String,
    /// What it is for.
    pub why: String,
}

/// Resource state: what has been spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Budget {
    /// Committed iterations so far.
    pub iterations_used: u32,
    /// Model calls so far (one per committed proposal round).
    pub model_calls_used: u32,
}

/// The five terminal outcomes of spec 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Termination {
    /// Required acceptance criteria independently passed.
    Verified,
    /// Best available result; verification incomplete.
    BestEffort,
    /// Human clarification or approval required.
    NeedsInput,
    /// Resource limits reached.
    BudgetExhausted,
    /// No acceptable continuation remains.
    Failed,
}

/// Every way the loop can refuse something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LrError {
    /// The task contract failed validation.
    InvalidContract(String),
    /// The proposal violated a controller policy; the message says which.
    InvalidProposal(String),
    /// A budget ran out.
    BudgetExhausted(String),
    /// A delta referenced an id that does not exist.
    UnknownReference(String),
    /// The same proposal arrived twice (idempotency, spec 9).
    DuplicateProposal(String),
}

impl std::fmt::Display for LrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidContract(why) => write!(f, "invalid task contract: {why}"),
            Self::InvalidProposal(why) => write!(f, "proposal rejected: {why}"),
            Self::BudgetExhausted(what) => write!(f, "budget exhausted: {what}"),
            Self::UnknownReference(id) => write!(f, "unknown reference: {id}"),
            Self::DuplicateProposal(id) => write!(f, "duplicate proposal: {id}"),
        }
    }
}

impl std::error::Error for LrError {}

/// The model's proposal: untrusted input (spec 11.1). It names an operation,
/// carries a structured state delta, and never commits anything by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    /// Unique proposal id; the controller rejects repeats.
    pub id: String,
    /// The proposed operation.
    pub operation: OperationKind,
    /// Why this operation, concise.
    pub rationale: String,
    /// What the model expects to learn (advisory only).
    pub expected_outcome: String,
    /// The proposed state changes, validated before any commit.
    pub delta: StateDelta,
}

/// The structured state changes one proposal may ask for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDelta {
    /// New established facts (each must cite evidence).
    pub knowledge: Vec<Knowledge>,
    /// New competing explanations.
    pub hypotheses: Vec<Hypothesis>,
    /// New observations.
    pub evidence: Vec<Evidence>,
    /// Status moves for evidence that already exists.
    pub status_updates: Vec<(String, EvidenceStatus)>,
    /// Question ids this proposal resolves.
    pub resolved_questions: Vec<String>,
    /// New artifacts.
    pub artifacts: Vec<Artifact>,
    /// New dependencies.
    pub dependencies: Vec<Dependency>,
}

/// One acceptance criterion and whether it is verified (goal state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionProgress {
    /// Index into `contract.acceptance_criteria`.
    pub index: usize,
    /// The criterion text.
    pub description: String,
    /// Whether verified evidence covers it.
    pub verified: bool,
}

/// The canonical, versioned reasoning state (spec 3.2): goal, knowledge,
/// hypothesis, evidence, uncertainty, dependency, execution, artifact and
/// resource state in one struct. Every commit bumps [`version`]; a rejected
/// proposal leaves the whole struct untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningState {
    /// Monotonic state version; 1 after initialization.
    pub version: u64,
    /// The contract this state is bound to.
    pub contract: TaskContract,
    /// Per-criterion progress (goal state).
    pub criteria: Vec<CriterionProgress>,
    /// Established facts with provenance.
    pub knowledge: Vec<Knowledge>,
    /// Competing explanations.
    pub hypotheses: Vec<Hypothesis>,
    /// Observations with provenance.
    pub evidence: Vec<Evidence>,
    /// Open questions.
    pub questions: Vec<Question>,
    /// Relationships between decisions.
    pub dependencies: Vec<Dependency>,
    /// Executed operations.
    pub execution: Vec<ActionRecord>,
    /// Generated files and outputs.
    pub artifacts: Vec<Artifact>,
    /// Spent resources.
    pub resources: Budget,
    /// Proposal ids already decided (dedup across retries and restarts).
    pub decided_proposals: Vec<String>,
    /// Whether a REQUEST_INPUT is pending user action.
    pub input_pending: bool,
}

impl ReasoningState {
    /// Initializes a state from a validated contract (event
    /// TASK_INITIALIZED, version 1).
    pub fn initialize(contract: TaskContract, at: u64) -> Result<(Self, Event), LrError> {
        contract.validate()?;
        let criteria = contract
            .acceptance_criteria
            .iter()
            .enumerate()
            .map(|(index, description)| CriterionProgress {
                index,
                description: description.clone(),
                verified: false,
            })
            .collect();
        let state = Self {
            version: 1,
            contract,
            criteria,
            knowledge: Vec::new(),
            hypotheses: Vec::new(),
            evidence: Vec::new(),
            questions: Vec::new(),
            dependencies: Vec::new(),
            execution: Vec::new(),
            artifacts: Vec::new(),
            resources: Budget::default(),
            decided_proposals: Vec::new(),
            input_pending: false,
        };
        let event = Event {
            at,
            kind: EventKind::TaskInitialized,
            version_after: Some(1),
            detail: state.contract.task_id.clone(),
        };
        Ok((state, event))
    }
}

/// The event vocabulary of spec 9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    TaskInitialized,
    ProposalCreated,
    OperationSelected,
    ObservationRecorded,
    HypothesisCreated,
    BranchCreated,
    StateCommitted,
    VerificationCompleted,
    TaskTerminated,
}

/// One committed event. SQLite persistence is Phase 4; the log and its
/// version-chain invariant are defined here so the store is a thin wrapper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Timestamp (unix seconds).
    pub at: u64,
    /// Which event.
    pub kind: EventKind,
    /// State version after this event, for committed transitions.
    pub version_after: Option<u64>,
    /// One-line detail (an id, an operation, a reason).
    pub detail: String,
}

/// Replays a log and returns the final state version. Every committed
/// transition must carry a version exactly one above the previous committed
/// version; a log may start at any version so a caller can replay one
/// iteration's slice. An empty log replays to version 0.
pub fn replay(events: &[Event]) -> Result<u64, LrError> {
    let mut version = 0u64;
    let mut seen_commit = false;
    for event in events {
        if let Some(after) = event.version_after {
            if seen_commit && after != version + 1 {
                return Err(LrError::InvalidProposal(format!(
                    "event chain breaks at version {after}"
                )));
            }
            version = after;
            seen_commit = true;
        }
    }
    Ok(version)
}

/// A bounded view of the state the model sees each iteration (spec 4, stage
/// A). Caps keep the projection small no matter how large the state grows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateProjection {
    /// The goal in one line.
    pub goal: String,
    /// Criteria and their verification status.
    pub criteria: Vec<(usize, bool)>,
    /// Up to five latest knowledge claims.
    pub knowledge: Vec<String>,
    /// Up to five latest active hypotheses.
    pub hypotheses: Vec<String>,
    /// Up to five latest evidence source references.
    pub evidence: Vec<String>,
    /// Open question count.
    pub open_questions: usize,
    /// Iterations used / allowed.
    pub iterations_used: u32,
    /// Model calls used / allowed.
    pub model_calls_used: u32,
    /// Operations the controller will consider this round.
    pub available_operations: Vec<OperationKind>,
}

const PROJECTION_ITEMS: usize = 5;

impl ReasoningState {
    /// Builds the bounded projection. All operations are available unless the
    /// repeated-operation limit currently blocks the last used one.
    pub fn project(&self) -> StateProjection {
        let all = [
            OperationKind::Explore,
            OperationKind::Hypothesize,
            OperationKind::Analyze,
            OperationKind::Experiment,
            OperationKind::Execute,
            OperationKind::Compare,
            OperationKind::Synthesize,
            OperationKind::Verify,
            OperationKind::RequestInput,
        ];
        let repeated =
            last_repeated_operation(self, self.contract.constraints.repeated_operation_limit);
        StateProjection {
            goal: self.contract.goal.clone(),
            criteria: self.criteria.iter().map(|c| (c.index, c.verified)).collect(),
            knowledge: self
                .knowledge
                .iter()
                .rev()
                .take(PROJECTION_ITEMS)
                .map(|k| k.claim.clone())
                .collect(),
            hypotheses: self
                .hypotheses
                .iter()
                .rev()
                .filter(|h| h.status == HypothesisStatus::Active)
                .take(PROJECTION_ITEMS)
                .map(|h| h.statement.clone())
                .collect(),
            evidence: self
                .evidence
                .iter()
                .rev()
                .take(PROJECTION_ITEMS)
                .map(|e| e.source_ref.clone())
                .collect(),
            open_questions: self.questions.iter().filter(|q| !q.resolved).count(),
            iterations_used: self.resources.iterations_used,
            model_calls_used: self.resources.model_calls_used,
            available_operations: all.into_iter().filter(|op| Some(*op) != repeated).collect(),
        }
    }
}

/// The operation that already ran `limit` consecutive times, if any.
fn last_repeated_operation(state: &ReasoningState, limit: u32) -> Option<OperationKind> {
    if limit == 0 || state.execution.len() < limit as usize {
        return None;
    }
    let tail = &state.execution[state.execution.len() - limit as usize..];
    let first = tail[0].operation;
    if tail.iter().all(|action| action.operation == first) {
        Some(first)
    } else {
        None
    }
}

/// The model interface (spec 10). Providers implement this through their own
/// adapters; the loop never sees a provider's private reasoning format.
pub trait ReasoningModel {
    /// Produces one proposal from the bounded projection.
    fn propose(&mut self, projection: &StateProjection) -> Result<Proposal, ModelError>;
}

/// A model-side failure. The controller records it and may terminate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelError(pub String);

/// Executes an approved operation and returns observations (spec 3.5). The
/// loop core never runs tools itself; the host wires this to its runners.
pub trait OperationExecutor {
    /// Runs the operation; observations come back with provenance filled in.
    fn execute(&mut self, operation: OperationKind, proposal: &Proposal) -> Vec<Evidence>;
}

/// The Hybrid Reasoning Controller (spec 3.4). Stateless policies; the
/// transition engine commits. The model proposes; the controller decides.
pub struct Controller;

impl Controller {
    /// Evaluates a proposal against the state. Pure validation: on success
    /// the caller may execute the operation and commit; on failure the
    /// canonical state is untouched.
    pub fn evaluate(state: &ReasoningState, proposal: &Proposal) -> Result<(), LrError> {
        let constraints = &state.contract.constraints;
        // Budgets apply across the whole loop (spec 11.8).
        if state.resources.iterations_used >= constraints.max_iterations {
            return Err(LrError::BudgetExhausted("iterations".into()));
        }
        if state.resources.model_calls_used >= constraints.max_model_calls {
            return Err(LrError::BudgetExhausted("model calls".into()));
        }
        // Idempotency: a proposal id decides exactly once (spec 9).
        if state.decided_proposals.iter().any(|id| id == &proposal.id) {
            return Err(LrError::DuplicateProposal(proposal.id.clone()));
        }
        if proposal.id.is_empty() || proposal.id.len() > 128 {
            return Err(LrError::InvalidProposal("proposal id is missing or oversized".into()));
        }
        // Provenance: every new knowledge item cites evidence that exists now
        // or arrives with this delta (spec 3.2). No citation, no commit.
        for item in &proposal.delta.knowledge {
            if item.claim.trim().is_empty() || item.id.is_empty() {
                return Err(LrError::InvalidProposal("knowledge item is empty".into()));
            }
            let known = item.evidence_ids.iter().all(|id| {
                state.evidence.iter().any(|e| e.id == *id)
                    || proposal.delta.evidence.iter().any(|e| e.id == *id)
            });
            if item.evidence_ids.is_empty() || !known {
                return Err(LrError::InvalidProposal(format!(
                    "knowledge {} cites no resolvable evidence",
                    item.id
                )));
            }
        }
        // Bounded branching (spec 6): the cap counts active hypotheses.
        let active = state
            .hypotheses
            .iter()
            .filter(|h| h.status == HypothesisStatus::Active)
            .count();
        let incoming = proposal
            .delta
            .hypotheses
            .iter()
            .filter(|h| h.status == HypothesisStatus::Active)
            .count();
        if active + incoming > constraints.max_branches as usize {
            return Err(LrError::InvalidProposal(format!(
                "branch cap is {}; refusing to open another hypothesis",
                constraints.max_branches
            )));
        }
        // Repeated operation limit (spec 7).
        if let Some(repeated) = last_repeated_operation(state, constraints.repeated_operation_limit)
        {
            if repeated == proposal.operation {
                return Err(LrError::InvalidProposal(format!(
                    "{repeated:?} already ran {} times in a row; switch operations",
                    constraints.repeated_operation_limit
                )));
            }
        }
        // Evidence integrity (spec 11.7): a model-generated observation can
        // never be verified, and verification needs a source reference.
        for (id, status) in &proposal.delta.status_updates {
            let evidence = state
                .evidence
                .iter()
                .find(|e| e.id == *id)
                .ok_or_else(|| LrError::UnknownReference(id.clone()))?;
            let verified = *status == EvidenceStatus::Verified
                && evidence.status != EvidenceStatus::Verified;
            if verified && evidence.origin == EvidenceOrigin::Model {
                return Err(LrError::InvalidProposal(format!(
                    "evidence {id} is model-generated; only a tool, test, user or repository can verify it"
                )));
            }
            if verified && evidence.source_ref.trim().is_empty() {
                return Err(LrError::InvalidProposal(format!(
                    "evidence {id} has no source reference; it cannot be verified"
                )));
            }
        }
        // Resolving a question requires the question to exist.
        for question_id in &proposal.delta.resolved_questions {
            if !state.questions.iter().any(|q| q.id == *question_id) {
                return Err(LrError::UnknownReference(question_id.clone()));
            }
        }
        // Artifacts stay bounded, relative and sane.
        for artifact in &proposal.delta.artifacts {
            if artifact.path.is_empty()
                || artifact.path.len() > 512
                || artifact.path.chars().any(char::is_control)
                || artifact.path.starts_with('/')
            {
                return Err(LrError::InvalidProposal(format!(
                    "artifact path {:?} is not a bounded relative path",
                    artifact.path
                )));
            }
        }
        Ok(())
    }

    /// Commits a validated delta atomically: applies every change, bumps the
    /// version, records the action and the budget, and returns the new
    /// version plus the events. Re-checks the time-sensitive policies
    /// (budget, idempotency) that can have moved since evaluate.
    pub fn commit(
        state: &mut ReasoningState,
        proposal: &Proposal,
        observations: Vec<Evidence>,
        at: u64,
    ) -> Result<(u64, Vec<Event>), LrError> {
        let constraints = &state.contract.constraints;
        if state.resources.iterations_used >= constraints.max_iterations {
            return Err(LrError::BudgetExhausted("iterations".into()));
        }
        if state.resources.model_calls_used >= constraints.max_model_calls {
            return Err(LrError::BudgetExhausted("model calls".into()));
        }
        if state.decided_proposals.iter().any(|id| id == &proposal.id) {
            return Err(LrError::DuplicateProposal(proposal.id.clone()));
        }
        let delta = &proposal.delta;
        // Referential integrity first: every status update must resolve.
        for (id, _) in &delta.status_updates {
            if state.evidence.iter().any(|e| e.id == *id)
                || delta.evidence.iter().any(|e| e.id == *id)
            {
                continue;
            }
            return Err(LrError::UnknownReference(id.clone()));
        }
        for question_id in &delta.resolved_questions {
            if !state.questions.iter().any(|q| q.id == *question_id) {
                return Err(LrError::UnknownReference(question_id.clone()));
            }
        }
        for knowledge in &delta.knowledge {
            if state.knowledge.iter().any(|k| k.id == knowledge.id) {
                return Err(LrError::InvalidProposal(format!(
                    "knowledge {} already exists",
                    knowledge.id
                )));
            }
        }
        // Commit.
        state.evidence.extend(delta.evidence.iter().cloned());
        state.evidence.extend(observations.iter().cloned());
        state.hypotheses.extend(delta.hypotheses.iter().cloned());
        state.knowledge.extend(delta.knowledge.iter().cloned());
        state.artifacts.extend(delta.artifacts.iter().cloned());
        state.dependencies.extend(delta.dependencies.iter().cloned());
        for (id, status) in &delta.status_updates {
            if let Some(evidence) = state.evidence.iter_mut().find(|e| e.id == *id) {
                evidence.status = *status;
            }
        }
        for question_id in &delta.resolved_questions {
            if let Some(question) = state.questions.iter_mut().find(|q| q.id == *question_id) {
                question.resolved = true;
            }
        }
        state.execution.push(ActionRecord {
            id: format!("a{}", state.execution.len() + 1),
            operation: proposal.operation,
            proposal_id: proposal.id.clone(),
            at,
        });
        state.resources.iterations_used += 1;
        state.resources.model_calls_used += 1;
        state.decided_proposals.push(proposal.id.clone());
        state.input_pending = proposal.operation == OperationKind::RequestInput;
        // Goal state: recompute criterion verification from evidence.
        for criterion in &mut state.criteria {
            let verified = state.evidence.iter().any(|e| {
                e.verifies_criterion == Some(criterion.index)
                    && e.status == EvidenceStatus::Verified
                    && (!state.contract.constraints.require_test_verification
                        || e.origin != EvidenceOrigin::Model)
            });
            criterion.verified = verified;
        }
        state.version += 1;
        let mut events = vec![
            Event {
                at,
                kind: EventKind::ProposalCreated,
                version_after: None,
                detail: proposal.id.clone(),
            },
            Event {
                at,
                kind: EventKind::OperationSelected,
                version_after: None,
                detail: format!("{:?}", proposal.operation),
            },
        ];
        for observation in &observations {
            events.push(Event {
                at,
                kind: EventKind::ObservationRecorded,
                version_after: None,
                detail: observation.id.clone(),
            });
        }
        for hypothesis in &delta.hypotheses {
            events.push(Event {
                at,
                kind: EventKind::HypothesisCreated,
                version_after: None,
                detail: hypothesis.id.clone(),
            });
        }
        events.push(Event {
            at,
            kind: EventKind::StateCommitted,
            version_after: Some(state.version),
            detail: proposal.id.clone(),
        });
        if state.criteria.iter().all(|c| c.verified) {
            events.push(Event {
                at,
                kind: EventKind::VerificationCompleted,
                version_after: None,
                detail: "all criteria verified".into(),
            });
        }
        Ok((state.version, events))
    }
}

/// What one full iteration (stages A–G) produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvanceOutcome {
    /// Whether a transition was committed.
    pub committed: bool,
    /// New state version, when committed.
    pub version: Option<u64>,
    /// Terminal status, when the loop should stop.
    pub termination: Option<Termination>,
    /// Events from this iteration.
    pub events: Vec<Event>,
}

fn budget_stop(state: &ReasoningState, at: u64, detail: &str) -> AdvanceOutcome {
    AdvanceOutcome {
        committed: false,
        version: None,
        termination: Some(termination_on_budget(state)),
        events: vec![Event {
            at,
            kind: EventKind::TaskTerminated,
            version_after: None,
            detail: detail.into(),
        }],
    }
}

/// Runs one controlled iteration (spec 4, stages A–G) against a model and an
/// executor. Failures return the terminal status without touching the state
/// beyond what was already committed.
pub fn advance(
    state: &mut ReasoningState,
    model: &mut dyn ReasoningModel,
    executor: &mut dyn OperationExecutor,
    at: u64,
) -> AdvanceOutcome {
    let constraints = state.contract.constraints.clone();
    if state.resources.iterations_used >= constraints.max_iterations {
        return budget_stop(state, at, "iteration budget reached");
    }
    if state.resources.model_calls_used >= constraints.max_model_calls {
        return budget_stop(state, at, "model-call budget reached");
    }
    // Stage A: projection. Stage B: the model proposes.
    let projection = state.project();
    let proposal = match model.propose(&projection) {
        Ok(proposal) => proposal,
        Err(ModelError(why)) => {
            return AdvanceOutcome {
                committed: false,
                version: None,
                termination: Some(Termination::Failed),
                events: vec![Event {
                    at,
                    kind: EventKind::TaskTerminated,
                    version_after: None,
                    detail: format!("model error: {why}"),
                }],
            };
        }
    };
    // Stage C: the controller decides.
    if let Err(error) = Controller::evaluate(state, &proposal) {
        let termination = match error {
            LrError::BudgetExhausted(_) => Some(Termination::BudgetExhausted),
            LrError::DuplicateProposal(_) => Some(Termination::Failed),
            // A rejected proposal leaves the canonical state unchanged
            // (spec 3.7); the loop reports and stops this iteration.
            _ => None,
        };
        return AdvanceOutcome {
            committed: false,
            version: None,
            termination,
            events: vec![Event {
                at,
                kind: EventKind::TaskTerminated,
                version_after: None,
                detail: format!("rejected: {error}"),
            }],
        };
    }
    // Stage D/E: execute and collect observations.
    let observations = executor.execute(proposal.operation, &proposal);
    // Stage F: commit the validated delta plus observations.
    match Controller::commit(state, &proposal, observations, at) {
        Ok((version, mut commit_events)) => {
            let mut events: Vec<Event> = Vec::new();
            events.append(&mut commit_events);
            // Stage G: verification and scheduling.
            let termination = evaluate_termination(state);
            if let Some(status) = termination {
                events.push(Event {
                    at,
                    kind: EventKind::TaskTerminated,
                    version_after: None,
                    detail: format!("{status:?}"),
                });
            }
            AdvanceOutcome {
                committed: true,
                version: Some(version),
                termination,
                events,
            }
        }
        Err(error) => AdvanceOutcome {
            committed: false,
            version: None,
            termination: None,
            events: vec![Event {
                at,
                kind: EventKind::TaskTerminated,
                version_after: None,
                detail: format!("rejected at commit: {error}"),
            }],
        },
    }
}

/// Budget exhaustion is VERIFIED when everything is already done, otherwise
/// BUDGET_EXHAUSTED (spec 8: VERIFIED never comes from the model's word).
fn termination_on_budget(state: &ReasoningState) -> Termination {
    if state.criteria.iter().all(|c| c.verified) {
        Termination::Verified
    } else {
        Termination::BudgetExhausted
    }
}

/// The termination protocol (spec 8). A model-generated completion claim
/// alone cannot establish termination: VERIFIED needs verified evidence on
/// every criterion.
pub fn evaluate_termination(state: &ReasoningState) -> Option<Termination> {
    let constraints = &state.contract.constraints;
    if state.criteria.iter().all(|c| c.verified) {
        return Some(Termination::Verified);
    }
    if state.input_pending {
        return Some(Termination::NeedsInput);
    }
    if state.resources.iterations_used >= constraints.max_iterations
        || state.resources.model_calls_used >= constraints.max_model_calls
    {
        return Some(termination_on_budget(state));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> TaskContract {
        TaskContract {
            task_id: "task-001".into(),
            goal: "Fix the cache invalidation bug".into(),
            acceptance_criteria: vec!["Root cause identified".into(), "Regression test passes".into()],
            constraints: Constraints::default(),
        }
    }

    fn evidence(
        id: &str,
        origin: EvidenceOrigin,
        criterion: Option<usize>,
        status: EvidenceStatus,
    ) -> Evidence {
        Evidence {
            id: id.into(),
            origin,
            recorded_at: 100,
            source_ref: match origin {
                EvidenceOrigin::Model => String::new(),
                _ => format!("cmd:{id}"),
            },
            verifies_criterion: criterion,
            status,
            relates_to: Vec::new(),
        }
    }

    fn knowledge(id: &str, cites: &[&str]) -> Knowledge {
        Knowledge {
            id: id.into(),
            claim: format!("Claim {id}"),
            evidence_ids: cites.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn proposal(id: &str, operation: OperationKind, delta: StateDelta) -> Proposal {
        Proposal {
            id: id.into(),
            operation,
            rationale: "because".into(),
            expected_outcome: "progress".into(),
            delta,
        }
    }

    fn initialized() -> ReasoningState {
        let (state, _) = ReasoningState::initialize(contract(), 0).expect("valid contract");
        state
    }

    #[test]
    fn contract_validation() {
        let mut bad = contract();
        bad.goal = String::new();
        assert_eq!(bad.validate(), Err(LrError::InvalidContract("goal is empty".into())));
        bad.goal = "Fix it".into();
        bad.acceptance_criteria.clear();
        assert!(bad.validate().is_err(), "criteria required");
        bad.acceptance_criteria = vec!["works".into()];
        bad.constraints.max_iterations = 0;
        assert!(bad.validate().is_err(), "budgets positive");
        bad.constraints.max_iterations = 12;
        assert_eq!(bad.validate(), Ok(()));
    }

    #[test]
    fn unsupported_claim_is_rejected_and_state_untouched() {
        let state = initialized();
        let before = state.clone();
        // A model claim with NO evidence: the classic unsupported suggestion.
        let delta = StateDelta { knowledge: vec![knowledge("k1", &[])], ..StateDelta::default() };
        let error =
            Controller::evaluate(&state, &proposal("p1", OperationKind::Analyze, delta)).unwrap_err();
        assert!(
            error.to_string().contains("no resolvable evidence"),
            "provenance rule bites: {error}"
        );
        assert_eq!(state, before, "rejection leaves canonical state untouched");
        assert_eq!(state.version, 1);
    }

    #[test]
    fn supported_claim_commits_and_bumps_version() {
        let mut state = initialized();
        let delta = StateDelta {
            evidence: vec![evidence("e1", EvidenceOrigin::Tool, None, EvidenceStatus::Provisional)],
            knowledge: vec![knowledge("k1", &["e1"])],
            ..StateDelta::default()
        };
        Controller::evaluate(&state, &proposal("p1", OperationKind::Analyze, delta.clone()))
            .expect("supported claim passes");
        let (version, commit_events) =
            Controller::commit(&mut state, &proposal("p1", OperationKind::Analyze, delta), Vec::new(), 5)
                .expect("commit works");
        assert_eq!(version, 2, "version bumps");
        assert_eq!(state.knowledge.len(), 1);
        assert_eq!(state.resources.iterations_used, 1);
        assert!(commit_events.iter().any(|e| e.kind == EventKind::ProposalCreated));
        assert!(commit_events.iter().any(|e| e.kind == EventKind::StateCommitted));
        assert_eq!(replay(&commit_events), Ok(2), "chain replays to the new version");
    }

    #[test]
    fn model_generated_evidence_cannot_become_verified() {
        let mut state = initialized();
        state
            .evidence
            .push(evidence("e1", EvidenceOrigin::Model, Some(0), EvidenceStatus::Provisional));
        // The model declares its own claim verified — refused (spec 11.2).
        let delta = StateDelta {
            status_updates: vec![("e1".into(), EvidenceStatus::Verified)],
            ..StateDelta::default()
        };
        let error =
            Controller::evaluate(&state, &proposal("p2", OperationKind::Verify, delta)).unwrap_err();
        assert!(
            error.to_string().contains("model-generated"),
            "model evidence stays provisional: {error}"
        );
        // A test-run origin can verify it.
        state.evidence[0] = evidence("e1", EvidenceOrigin::Test, Some(0), EvidenceStatus::Provisional);
        let delta = StateDelta {
            status_updates: vec![("e1".into(), EvidenceStatus::Verified)],
            ..StateDelta::default()
        };
        Controller::evaluate(&state, &proposal("p3", OperationKind::Verify, delta))
            .expect("test origin verifies");
    }

    #[test]
    fn termination_requires_verified_evidence_per_criterion() {
        let mut state = initialized();
        state
            .evidence
            .push(evidence("e1", EvidenceOrigin::Test, Some(0), EvidenceStatus::Verified));
        state.criteria[0].verified = true;
        assert_eq!(
            evaluate_termination(&state),
            None,
            "unverified criterion keeps the task open"
        );
        state
            .evidence
            .push(evidence("e2", EvidenceOrigin::Test, Some(1), EvidenceStatus::Verified));
        state.criteria[1].verified = true;
        assert_eq!(evaluate_termination(&state), Some(Termination::Verified));
    }

    #[test]
    fn budget_exhaustion_terminates_without_a_model_claim() {
        let mut state = initialized();
        state.resources.iterations_used = state.contract.constraints.max_iterations;
        assert_eq!(
            evaluate_termination(&state),
            Some(Termination::BudgetExhausted),
            "budget out, criteria unverified: BUDGET_EXHAUSTED"
        );
        for criterion in state.criteria.iter_mut() {
            criterion.verified = true;
        }
        assert_eq!(evaluate_termination(&state), Some(Termination::Verified));
    }

    #[test]
    fn repeated_operation_limit_and_branch_cap() {
        let mut state = initialized();
        for index in 0..2 {
            state.execution.push(ActionRecord {
                id: format!("a{index}"),
                operation: OperationKind::Explore,
                proposal_id: format!("p{index}"),
                at: index as u64,
            });
        }
        let error = Controller::evaluate(
            &state,
            &proposal("p9", OperationKind::Explore, StateDelta::default()),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("switch operations"),
            "two explores in a row block a third: {error}"
        );
        Controller::evaluate(
            &state,
            &proposal("p10", OperationKind::Hypothesize, StateDelta::default()),
        )
        .expect("switching operations is allowed");
        for index in 0..3 {
            state.hypotheses.push(Hypothesis {
                id: format!("h{index}"),
                statement: format!("Hypothesis {index}"),
                status: HypothesisStatus::Active,
            });
        }
        let delta = StateDelta {
            hypotheses: vec![Hypothesis {
                id: "h4".into(),
                statement: "One more".into(),
                status: HypothesisStatus::Active,
            }],
            ..StateDelta::default()
        };
        let error =
            Controller::evaluate(&state, &proposal("p11", OperationKind::Hypothesize, delta))
                .unwrap_err();
        assert!(error.to_string().contains("branch cap is 3"), "{error}");
    }

    #[test]
    fn duplicate_proposal_and_unknown_references() {
        let mut state = initialized();
        let delta = StateDelta {
            evidence: vec![evidence("e1", EvidenceOrigin::Tool, None, EvidenceStatus::Provisional)],
            ..StateDelta::default()
        };
        let same = proposal("same-id", OperationKind::Analyze, delta);
        Controller::evaluate(&state, &same).expect("first time passes");
        Controller::commit(&mut state, &same, Vec::new(), 1).expect("commits");
        let error = Controller::evaluate(&state, &same).unwrap_err();
        assert_eq!(error, LrError::DuplicateProposal("same-id".into()));
        let state = initialized();
        let delta = StateDelta {
            status_updates: vec![("ghost".into(), EvidenceStatus::Verified)],
            ..StateDelta::default()
        };
        let error =
            Controller::evaluate(&state, &proposal("p12", OperationKind::Verify, delta)).unwrap_err();
        assert_eq!(error, LrError::UnknownReference("ghost".into()));
        let delta = StateDelta {
            resolved_questions: vec!["ghost-q".into()],
            ..StateDelta::default()
        };
        let error =
            Controller::evaluate(&state, &proposal("p13", OperationKind::Verify, delta)).unwrap_err();
        assert_eq!(error, LrError::UnknownReference("ghost-q".into()));
    }

    #[test]
    fn artifact_paths_are_bounded_and_projection_capped() {
        let state = initialized();
        let delta = StateDelta {
            artifacts: vec![Artifact { path: "/etc/passwd".into(), why: "nope".into() }],
            ..StateDelta::default()
        };
        let error =
            Controller::evaluate(&state, &proposal("p14", OperationKind::Execute, delta)).unwrap_err();
        assert!(error.to_string().contains("bounded relative path"), "{error}");
        let mut state = initialized();
        for index in 0..40 {
            state.evidence.push(evidence(
                &format!("e{index}"),
                EvidenceOrigin::Tool,
                None,
                EvidenceStatus::Provisional,
            ));
            state.knowledge.push(knowledge(&format!("k{index}"), &["e1"]));
        }
        let projection = state.project();
        assert_eq!(projection.knowledge.len(), 5, "knowledge capped");
        assert_eq!(projection.evidence.len(), 5, "evidence capped");
    }

    #[test]
    fn event_chain_replay_validates_versions() {
        let (state, events) = ReasoningState::initialize(contract(), 0).unwrap();
        assert_eq!(state.version, 1);
        assert_eq!(replay(std::slice::from_ref(&events)), Ok(1));
        assert_eq!(replay(&[]), Ok(0), "empty log: nothing committed");
        let broken = vec![
            Event { at: 0, kind: EventKind::StateCommitted, version_after: Some(1), detail: String::new() },
            Event { at: 1, kind: EventKind::StateCommitted, version_after: Some(3), detail: String::new() },
        ];
        assert!(replay(&broken).is_err(), "a skipped version breaks the chain");
    }

    #[test]
    fn full_iteration_runs_stages_a_to_g() {
        let mut state = initialized();
        // A scripted model: first an ANALYZE with a supported claim, then VERIFY.
        let mut proposals = vec![
            proposal(
                "p1",
                OperationKind::Analyze,
                StateDelta {
                    evidence: vec![evidence("e1", EvidenceOrigin::Tool, Some(0), EvidenceStatus::Provisional)],
                    knowledge: vec![knowledge("k1", &["e1"])],
                    ..StateDelta::default()
                },
            ),
        ];
        let mut model = ScriptedModel { proposals: &mut proposals, error: None };
        let mut executor = ScriptedExecutor {
            observations: vec![evidence("e2", EvidenceOrigin::Test, Some(1), EvidenceStatus::Provisional)],
        };
        let outcome = advance(&mut state, &mut model, &mut executor, 10);
        assert!(outcome.committed, "first iteration commits");
        assert_eq!(outcome.version, Some(2));
        assert!(state.knowledge.iter().any(|k| k.id == "k1"));
        assert!(state.evidence.iter().any(|e| e.id == "e2"), "executor observations recorded");
        assert!(outcome.events.iter().any(|e| e.kind == EventKind::ObservationRecorded));
        // Second iteration: VERIFY verifies both criteria through the recorded
        // evidence; the done-gate opens only through evidence.
        let mut proposals = vec![proposal(
            "p2",
            OperationKind::Verify,
            StateDelta {
                status_updates: vec![
                    ("e1".into(), EvidenceStatus::Verified),
                    ("e2".into(), EvidenceStatus::Verified),
                ],
                ..StateDelta::default()
            },
        )];
        let mut model = ScriptedModel { proposals: &mut proposals, error: None };
        let mut executor = ScriptedExecutor { observations: Vec::new() };
        let outcome = advance(&mut state, &mut model, &mut executor, 20);
        assert!(outcome.committed);
        assert_eq!(
            outcome.termination,
            Some(Termination::Verified),
            "done-gate satisfied by evidence"
        );
        assert!(outcome.events.iter().any(|e| e.kind == EventKind::TaskTerminated));
    }

    #[test]
    fn model_failure_fails_the_task_without_touching_state() {
        let mut state = initialized();
        let before = state.clone();
        let mut proposals = Vec::new();
        let mut model = ScriptedModel { proposals: &mut proposals, error: Some("provider down".into()) };
        let mut executor = ScriptedExecutor { observations: Vec::new() };
        let outcome = advance(&mut state, &mut model, &mut executor, 10);
        assert!(!outcome.committed);
        assert_eq!(outcome.termination, Some(Termination::Failed));
        assert_eq!(state, before, "state untouched");
    }

    /// A scripted model for tests: hands out queued proposals in order.
    struct ScriptedModel<'a> {
        proposals: &'a mut Vec<Proposal>,
        error: Option<String>,
    }

    impl ReasoningModel for ScriptedModel<'_> {
        fn propose(&mut self, _projection: &StateProjection) -> Result<Proposal, ModelError> {
            if let Some(why) = &self.error {
                return Err(ModelError(why.clone()));
            }
            if self.proposals.is_empty() {
                return Err(ModelError("script exhausted".into()));
            }
            Ok(self.proposals.remove(0))
        }
    }

    /// A scripted executor: returns queued observations for any operation.
    struct ScriptedExecutor {
        observations: Vec<Evidence>,
    }

    impl OperationExecutor for ScriptedExecutor {
        fn execute(&mut self, _operation: OperationKind, _proposal: &Proposal) -> Vec<Evidence> {
            std::mem::take(&mut self.observations)
        }
    }
}
