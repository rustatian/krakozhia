ALTER TABLE tutorial_comments
    DROP CONSTRAINT IF EXISTS tutorial_comments_side_check,
    ADD CONSTRAINT tutorial_comments_side_check
        CHECK (side IN ('file', 'before', 'after', 'general'));
