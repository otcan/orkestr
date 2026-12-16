ALTER TABLE conversation_settings ADD COLUMN goal_footer INTEGER
    CHECK (goal_footer IN (0, 1));
