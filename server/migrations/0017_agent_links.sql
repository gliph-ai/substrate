-- Agent links: a session link that carries the developer's own lines for the agent
-- (instructions, steps before and after the task) and what the agent may do on its own.
ALTER TABLE access_links ADD COLUMN instructions TEXT NOT NULL DEFAULT '';
-- One step per line.
ALTER TABLE access_links ADD COLUMN pre_steps TEXT NOT NULL DEFAULT '';
ALTER TABLE access_links ADD COLUMN post_steps TEXT NOT NULL DEFAULT '';
-- {"preview":"yes","publish":"ask","cleanup":"yes"}: substrate_proto::ACTIONS and ACTION_LEVELS.
ALTER TABLE access_links ADD COLUMN actions JSONB NOT NULL DEFAULT '{}';
-- Anyone who has the link can use it. Each person is a visitor with a hidden account of
-- their own, so one visitor never sees another's conversations.
ALTER TABLE access_links ADD COLUMN shared BOOLEAN NOT NULL DEFAULT false;

CREATE TABLE link_visitors (
  account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  link_id    TEXT NOT NULL REFERENCES access_links(id) ON DELETE CASCADE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX link_visitors_link ON link_visitors(link_id);

-- What the agent asked to do in a conversation (`substrate action`), and what came of it.
-- state: allowed (done on the link's own permission) | asked (the person decides) |
-- approved | declined | used (an approval, spent) | stale (a newer preview replaced it) |
-- refused | cleaned (a preview that was removed).
CREATE TABLE link_actions (
  id              TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
  message_id      TEXT NOT NULL,
  link_id         TEXT NOT NULL,
  action          TEXT NOT NULL,
  state           TEXT NOT NULL,
  text            TEXT NOT NULL DEFAULT '',
  url             TEXT NOT NULL DEFAULT '',
  created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
  decided_at      TIMESTAMPTZ
);
CREATE INDEX link_actions_conversation ON link_actions(conversation_id, created_at);
