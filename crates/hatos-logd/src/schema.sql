PRAGMA auto_vacuum = INCREMENTAL;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = FULL;

CREATE TABLE IF NOT EXISTS logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    received_at INTEGER NOT NULL,
    timestamp TEXT NOT NULL,
    host TEXT NOT NULL,
    unit TEXT NOT NULL,
    pid TEXT NOT NULL,
    kind TEXT NOT NULL,
    message TEXT NOT NULL,
    raw BLOB NOT NULL,
    sequence INTEGER,
    UNIQUE (host, sequence)
);
CREATE VIRTUAL TABLE IF NOT EXISTS logs_fts USING fts5(
    message, unit, host, content='logs', content_rowid='id'
);
CREATE TRIGGER IF NOT EXISTS logs_insert AFTER INSERT ON logs BEGIN
    INSERT INTO logs_fts(rowid, message, unit, host)
    VALUES (new.id, new.message, new.unit, new.host);
END;
CREATE TRIGGER IF NOT EXISTS logs_delete AFTER DELETE ON logs BEGIN
    INSERT INTO logs_fts(logs_fts, rowid, message, unit, host)
    VALUES ('delete', old.id, old.message, old.unit, old.host);
END;
CREATE TABLE IF NOT EXISTS archive_queue (
    log_id INTEGER PRIMARY KEY
);
