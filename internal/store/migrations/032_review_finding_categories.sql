ALTER TABLE review_findings
    DROP CONSTRAINT IF EXISTS review_findings_category_check,
    ADD CONSTRAINT review_findings_category_check
        CHECK (category IN (
            'bug',
            'security',
            'concurrency',
            'data_loss',
            'standards',
            'spec',
            'test',
            'performance',
            'simplification',
            'dead_test',
            'other'
        ));
