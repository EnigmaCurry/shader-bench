-- Which API a server is spoken to with:
--   chat:      POST /chat/completions, the common OpenAI-compatible format
--   responses: POST /responses, which OpenAI requires for reasoning models
--              that use tools
ALTER TABLE endpoint ADD COLUMN api TEXT NOT NULL DEFAULT 'chat' CHECK (api IN ('chat','responses'));
