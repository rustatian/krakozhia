//! Remote reviewer activity stubs for `REVIEW_WORKER_QUEUE`.

use krakozhia_protocol::temporal::{
    ACTIVITY_DEDUPLICATE_FINDINGS, ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY,
    ACTIVITY_REVIEW_GENERAL, ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_VERIFY_FINDINGS, DeduplicateInput, DeduplicateOutcome, GeneralReviewInput,
    PlanOutcome, PlanReviewInput, SpecialistReviewInput, StepOutcome, VerifyBatchInput,
    VerifyBatchOutcome,
};
use temporalio_macros::activity_definitions;
use temporalio_sdk::activities::ActivityError;

pub(crate) struct RemoteReviewActivities;

#[activity_definitions]
impl RemoteReviewActivities {
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub fn plan_review(_input: PlanReviewInput) -> Result<PlanOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub fn review_general(_input: GeneralReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_REVIEW_CORRECTNESS_SECURITY)]
    pub fn review_correctness_security(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION)]
    pub fn review_standards_simplification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_REVIEW_TESTS_VERIFICATION)]
    pub fn review_tests_verification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS)]
    pub fn review_performance_systems(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_REVIEW_INFRA_OPS)]
    pub fn review_infra_ops(_input: SpecialistReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_DEDUPLICATE_FINDINGS)]
    pub fn deduplicate_findings(
        _input: DeduplicateInput,
    ) -> Result<DeduplicateOutcome, ActivityError> {
        unimplemented!()
    }

    #[activity(name = ACTIVITY_VERIFY_FINDINGS)]
    pub fn verify_findings(_input: VerifyBatchInput) -> Result<VerifyBatchOutcome, ActivityError> {
        unimplemented!()
    }
}
