ALTER TABLE review_finding_messages
    DROP CONSTRAINT IF EXISTS review_finding_messages_stance_check,
    ADD CONSTRAINT review_finding_messages_stance_check
        CHECK (stance IN ('', 'challenge', 'question', 'maintained', 'revised', 'withdrawn', 'failed'));
