-- shader-bench: model endpoints, prompts, sessions and everything recorded
-- while a model works on a shader.

-- A model reachable over an OpenAI-compatible chat API.
CREATE TABLE endpoint (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,     -- label shown in the UI, e.g. 'qwen4 IQ4_XS'
    base_url    TEXT NOT NULL,            -- up to and including /v1
    api_key     TEXT,
    model       TEXT NOT NULL,            -- model id sent in requests
    vision      INTEGER NOT NULL DEFAULT 1 CHECK (vision IN (0,1)),  -- send screenshots as images
    notes       TEXT NOT NULL DEFAULT '',
    archived    INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
    created_at  DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);

-- A one-shot prompt. Rows are never edited: saving a changed prompt adds a
-- row, so every run points at the exact text it was given.
CREATE TABLE prompt (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL,
    body        TEXT NOT NULL,
    created_at  DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);

-- One conversation with a model about one shader.
--   interactive: a person and the model take turns.
--   benchmark:   one prompt, then the model works alone until it calls `done`.
CREATE TABLE session (
    id               INTEGER PRIMARY KEY,
    kind             TEXT NOT NULL CHECK (kind IN ('interactive','benchmark')),
    title            TEXT NOT NULL DEFAULT '',
    endpoint_id      INTEGER REFERENCES endpoint(id),
    -- Copied from the endpoint when the session starts, so later edits to
    -- the endpoint do not rewrite history.
    endpoint_name    TEXT NOT NULL,
    base_url         TEXT NOT NULL,
    model            TEXT NOT NULL,
    vision           INTEGER NOT NULL CHECK (vision IN (0,1)),
    -- What the server said about itself when the session started
    -- (/v1/models and llama.cpp's /props), as JSON. Holds the quant and
    -- context size for a llama.cpp server.
    server_info      TEXT,
    system_prompt    TEXT NOT NULL,
    prompt_id        INTEGER REFERENCES prompt(id),
    -- Sampling and limits for this session, as JSON (see agent::Params).
    params           TEXT NOT NULL,
    -- idle:      interactive session waiting for the person
    -- queued:    benchmark waiting for the model to be free
    -- running:   the model is working
    -- done:      benchmark ended by the model calling `done`
    -- no_done:   benchmark ended by the model answering without a tool call
    -- max_steps, timeout, error, cancelled: ended by the harness
    status           TEXT NOT NULL DEFAULT 'idle'
                     CHECK (status IN ('idle','queued','running','done','no_done',
                                       'max_steps','timeout','error','cancelled')),
    error            TEXT,
    done_summary     TEXT,
    rating           INTEGER CHECK (rating BETWEEN 1 AND 5),
    notes            TEXT NOT NULL DEFAULT '',
    created_at       DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP),
    started_at       DATETIME,
    finished_at      DATETIME,
    -- Wall-clock time the model spent working, summed over turns.
    active_ms        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX session_prompt_idx ON session(prompt_id);

-- The conversation as sent to the model: `body` is one chat message as JSON.
-- Screenshots are stored once, in `screenshot`; an image part here holds
-- {"type":"screenshot","id":N} and is expanded when the request is built.
CREATE TABLE message (
    id          INTEGER PRIMARY KEY,
    session_id  INTEGER NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    role        TEXT NOT NULL,
    body        TEXT NOT NULL,
    created_at  DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);
CREATE INDEX message_session_idx ON message(session_id, id);

-- One chat-completion request.
CREATE TABLE request (
    id                 INTEGER PRIMARY KEY,
    session_id         INTEGER NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    started_at         DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP),
    wall_ms            INTEGER,          -- send to last byte
    first_token_ms     INTEGER,          -- send to first generated token
    prompt_tokens      INTEGER,
    cached_tokens      INTEGER,          -- part of the prompt served from cache
    completion_tokens  INTEGER,
    -- Speeds as measured by the server (llama.cpp `timings`), when given.
    prompt_tps         REAL,
    gen_tps            REAL,
    finish_reason      TEXT,
    tool_calls         INTEGER NOT NULL DEFAULT 0,
    error              TEXT
);
CREATE INDEX request_session_idx ON request(session_id, id);

-- Every version of the shader, from the model or from the person.
CREATE TABLE shader (
    id           INTEGER PRIMARY KEY,
    session_id   INTEGER NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    author       TEXT NOT NULL CHECK (author IN ('model','user')),
    source       TEXT NOT NULL,
    compiled     INTEGER NOT NULL CHECK (compiled IN (0,1)),
    compile_log  TEXT NOT NULL DEFAULT '',
    created_at   DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);
CREATE INDEX shader_session_idx ON shader(session_id, id);

CREATE TABLE screenshot (
    id          INTEGER PRIMARY KEY,
    session_id  INTEGER NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    shader_id   INTEGER NOT NULL REFERENCES shader(id) ON DELETE CASCADE,
    time        REAL NOT NULL,           -- iTime of the frame
    stats       TEXT NOT NULL,           -- render::FrameStats as JSON
    png         BLOB NOT NULL,
    created_at  DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);
CREATE INDEX screenshot_session_idx ON screenshot(session_id, id);

CREATE TABLE tool_call (
    id           INTEGER PRIMARY KEY,
    session_id   INTEGER NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    request_id   INTEGER NOT NULL REFERENCES request(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    arguments    TEXT NOT NULL,          -- as the model wrote them
    ok           INTEGER NOT NULL CHECK (ok IN (0,1)),
    result       TEXT NOT NULL,          -- text returned to the model
    shader_id    INTEGER REFERENCES shader(id),
    screenshot_id INTEGER REFERENCES screenshot(id),
    duration_ms  INTEGER NOT NULL,
    created_at   DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);
CREATE INDEX tool_call_session_idx ON tool_call(session_id, id);
