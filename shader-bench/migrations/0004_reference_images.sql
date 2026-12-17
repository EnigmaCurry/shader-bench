-- Reference images a person attaches to a prompt or a message, to show the
-- model what they are after. Stored as uploaded (the browser scales them
-- down first).
CREATE TABLE image (
    id          INTEGER PRIMARY KEY,
    mime        TEXT NOT NULL,
    data        BLOB NOT NULL,
    created_at  DATETIME NOT NULL DEFAULT (CURRENT_TIMESTAMP)
);

-- The images of a prompt, as a JSON array of image ids in order. Part of
-- what makes a prompt version: the same text with different images is a
-- different prompt.
ALTER TABLE prompt ADD COLUMN images TEXT NOT NULL DEFAULT '[]';
