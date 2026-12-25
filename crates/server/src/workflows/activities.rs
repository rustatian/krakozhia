//! Typed remote activity declarations for `agy` and `codex` queues.

use krakozhia_protocol::temporal::{
    ACTIVITY_CODEX_REVIEW, ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY,
    ACTIVITY_REVIEW_GENERAL, ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_SYNTHESIZE_FINDINGS, CodexReviewInput, GeneralReviewInput, PlanOutcome,
    PlanReviewInput, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use temporalio_macros::activity_definitions;
use temporalio_sdk::activities::ActivityError;

/// Declarations for remote Codex activities hosted on `CODEX_QUEUE`.
pub struct RemoteCodexActivities;

#[activity_definitions]
impl RemoteCodexActivities {
    /// Executes a full independent review on `CODEX_QUEUE`.
    #[activity(name = ACTIVITY_CODEX_REVIEW)]
    pub fn codex_review(_input: CodexReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }
}

/// Declarations for remote Agy activities hosted on `AGY_QUEUE`.
pub struct RemoteAgyActivities;

#[activity_definitions]
impl RemoteAgyActivities {
    /// Runs the Stage 1 specialist planner on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub fn plan_review(_input: PlanReviewInput) -> Result<PlanOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the tiny-diff general reviewer on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub fn review_general(_input: GeneralReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the correctness and security specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_CORRECTNESS_SECURITY)]
    pub fn review_correctness_security(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the standards and simplification specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION)]
    pub fn review_standards_simplification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the tests and verification specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_TESTS_VERIFICATION)]
    pub fn review_tests_verification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the performance and systems specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS)]
    pub fn review_performance_systems(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the infrastructure and operations specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_INFRA_OPS)]
    pub fn review_infra_ops(_input: SpecialistReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the Stage 2 finding synthesizer on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_SYNTHESIZE_FINDINGS)]
    pub fn synthesize_findings(_input: SynthesizeInput) -> Result<SynthesisOutcome, ActivityError> {
        unimplemented!()
    }
}
