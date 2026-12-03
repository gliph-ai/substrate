-- When the agent asked the tester: an unanswered question closes 24 hours later.
ALTER TABLE messages ADD COLUMN asked_at timestamptz;
UPDATE messages SET asked_at = updated_at WHERE stage = 'awaiting_sender';
