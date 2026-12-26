PRAGMA user_version=1;
CREATE TABLE metadata (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    library TEXT NOT NULL,
    vault TEXT NOT NULL,
    pending TEXT,
    package TEXT,
    serial INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE sources (
    id TEXT PRIMARY KEY,
    identity TEXT UNIQUE NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    last_event INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
    trashed INTEGER NOT NULL DEFAULT 0 CHECK(trashed IN (0,1)),
    state TEXT NOT NULL DEFAULT 'unread' CHECK(state IN ('unread','reading','read')),
    reading TEXT,
    block INTEGER NOT NULL DEFAULT 0 CHECK(block>=0),
    pos INTEGER NOT NULL DEFAULT 0 CHECK(pos>=0)
) STRICT;
CREATE INDEX recent ON sources(last_event DESC);
CREATE TABLE revisions (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    digest TEXT NOT NULL,
    title TEXT NOT NULL, author TEXT NOT NULL, published TEXT NOT NULL,
    platform TEXT NOT NULL, url TEXT NOT NULL, scope TEXT NOT NULL,
    preview TEXT NOT NULL, created INTEGER NOT NULL,
    score INTEGER NOT NULL, missing INTEGER NOT NULL, saved INTEGER NOT NULL,
    folded TEXT NOT NULL, payload TEXT NOT NULL,
    UNIQUE (source,digest), UNIQUE (source,id)
) STRICT;
-- Thin projection for the metadata pass. Never read the body to filter titles.
CREATE INDEX headings ON revisions(title,author,source);
CREATE INDEX preferred ON revisions(source,score DESC,seq DESC);
CREATE TABLE events (
    seq INTEGER PRIMARY KEY,
    request TEXT NOT NULL UNIQUE, digest TEXT NOT NULL,
    source TEXT NOT NULL, revision TEXT NOT NULL, created INTEGER NOT NULL,
    note TEXT NOT NULL, duplicate INTEGER NOT NULL,
    undone INTEGER NOT NULL DEFAULT 0 CHECK(undone IN (0,1)),
    FOREIGN KEY (source,revision) REFERENCES revisions(source,id) ON DELETE CASCADE
) STRICT;
CREATE INDEX by_source ON events(source,seq DESC);
CREATE TABLE retired (request TEXT PRIMARY KEY) STRICT;
CREATE TABLE event_history (
    request TEXT NOT NULL REFERENCES events(request) ON DELETE CASCADE,
    revision TEXT NOT NULL REFERENCES revisions(id) ON DELETE CASCADE,
    PRIMARY KEY (revision,request)
) STRICT;
CREATE TABLE images (
    revision TEXT NOT NULL REFERENCES revisions(id) ON DELETE CASCADE,
    slot INTEGER NOT NULL, hash TEXT NOT NULL,
    PRIMARY KEY(revision,slot)
) STRICT;
CREATE INDEX image_refs ON images(hash);
CREATE TABLE projects (
    source TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    project TEXT NOT NULL,
    PRIMARY KEY(source,project)
) STRICT;
-- Pairwise, reversible associations. Neither side changes owner or identity.
CREATE TABLE related (
    left_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    right_id TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    PRIMARY KEY(left_id,right_id),
    CHECK(left_id < right_id)
) STRICT;
CREATE INDEX related_to ON related(right_id,left_id);
CREATE TABLE anchors (
    id TEXT PRIMARY KEY,
    revision TEXT NOT NULL REFERENCES revisions(id) ON DELETE CASCADE,
    ranges TEXT NOT NULL, quote TEXT NOT NULL, comment TEXT NOT NULL,
    citation INTEGER NOT NULL CHECK(citation IN (0,1)),
    confirmed INTEGER NOT NULL CHECK(confirmed IN (0,1))
) STRICT;
CREATE INDEX by_revision ON anchors(revision);
CREATE VIEW visible AS
SELECT r.* FROM revisions r
WHERE EXISTS (SELECT 1 FROM event_history h JOIN events e ON e.request=h.request
               WHERE h.revision=r.id AND e.undone=0)
   OR EXISTS (SELECT 1 FROM anchors a WHERE a.revision=r.id)
   OR NOT EXISTS (SELECT 1 FROM events e WHERE e.source=r.source AND e.undone=0);
