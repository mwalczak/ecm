-- Web pages teachers share with each other: a dictionary, a listening site, a good video. Each address once.
CREATE TABLE links (
    id          uuid PRIMARY KEY,
    url         text NOT NULL CHECK (url ~ '^https?://'),
    -- The address compared for duplicates: lowercase host, no trailing slash or fragment.
    url_key     text NOT NULL UNIQUE,
    title       text NOT NULL,
    description text,
    -- A free-text group, e.g. "Listening" or "Grammar websites".
    section     text NOT NULL,
    shared_by   uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX links_section ON links (lower(section), created_at DESC);
