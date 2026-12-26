//! Typed remote activity declarations for `REVIEW_WORKER_QUEUE`.

use krakozhia_protocol::temporal::{
    ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY, ACTIVITY_REVIEW_GENERAL,
    ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_SYNTHESIZE_FINDINGS, GeneralReviewInput, PlanOutcome, PlanReviewInput,
    SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use temporalio_macros::activity_definitions;
use temporalio_sdk::activities::ActivityError;

/// Declarations for remote reviewer activities hosted on `REVIEW_WORKER_QUEUE`.
pub struct RemoteReviewActivities;

#[activity_definitions]
impl RemoteReviewActivities {
    /// Runs the Stage 1 specialist planner.
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub fn plan_review(_input: PlanReviewInput) -> Result<PlanOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the tiny-diff or fallback general reviewer.
    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub fn review_general(_input: GeneralReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the correctness and security specialist.
    #[activity(name = ACTIVITY_REVIEW_CORRECTNESS_SECURITY)]
    pub fn review_correctness_security(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the standards and simplification specialist.
    #[activity(name = ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION)]
    pub fn review_standards_simplification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the tests and verification specialist.
    #[activity(name = ACTIVITY_REVIEW_TESTS_VERIFICATION)]
    pub fn review_tests_verification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the performance and systems specialist.
    #[activity(name = ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS)]
    pub fn review_performance_systems(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the infrastructure and operations specialist.
    #[activity(name = ACTIVITY_REVIEW_INFRA_OPS)]
    pub fn review_infra_ops(_input: SpecialistReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the Stage 2 finding synthesizer.
    #[activity(name = ACTIVITY_SYNTHESIZE_FINDINGS)]
    pub fn synthesize_findings(_input: SynthesizeInput) -> Result<SynthesisOutcome, ActivityError> {
        unimplemented!()
    }
}
