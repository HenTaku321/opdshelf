PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA foreign_keys=ON;
PRAGMA cache_size=-1024;
PRAGMA temp_store=FILE;
PRAGMA mmap_size=0;
PRAGMA wal_autocheckpoint=256;
CREATE TABLE IF NOT EXISTS books(
 id TEXT PRIMARY KEY, meta TEXT NOT NULL CHECK(json_valid(meta)), rev INTEGER NOT NULL DEFAULT 0,
 title TEXT GENERATED ALWAYS AS (meta->>'title') VIRTUAL,
 status TEXT GENERATED ALWAYS AS (coalesce(meta->>'status','unread')) VIRTUAL,
 added INTEGER NOT NULL DEFAULT(unixepoch())
);
CREATE INDEX IF NOT EXISTS by_title ON books(title COLLATE NOCASE,id);
CREATE INDEX IF NOT EXISTS by_state ON books(status,id);
CREATE INDEX IF NOT EXISTS by_added ON books(added,id);
CREATE INDEX IF NOT EXISTS by_rev ON books(rev);
CREATE TABLE IF NOT EXISTS files(
 id TEXT PRIMARY KEY, book TEXT NOT NULL REFERENCES books(id), path TEXT NOT NULL, source TEXT NOT NULL,
 stamp TEXT NOT NULL, size INTEGER NOT NULL, modified INTEGER NOT NULL, format TEXT NOT NULL,
 doc TEXT, filename_md5 TEXT, sha TEXT, health TEXT NOT NULL DEFAULT 'pending', cover INTEGER NOT NULL DEFAULT 0,
 present INTEGER NOT NULL DEFAULT 1, pinned INTEGER DEFAULT 0, checked INTEGER DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS by_path ON files(source,path) WHERE present=1;
CREATE INDEX IF NOT EXISTS by_stamp ON files(source,stamp,size);
CREATE INDEX IF NOT EXISTS by_book ON files(book,present);
CREATE INDEX IF NOT EXISTS by_hash ON files(sha,size);
CREATE INDEX IF NOT EXISTS by_doc ON files(doc);
CREATE INDEX IF NOT EXISTS by_filename ON files(filename_md5);
CREATE INDEX IF NOT EXISTS by_check ON files(present,checked);
CREATE TABLE IF NOT EXISTS shelves(name TEXT PRIMARY KEY,rule TEXT);
CREATE TABLE IF NOT EXISTS log(seq INTEGER PRIMARY KEY AUTOINCREMENT, book TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS edits(batch TEXT,book TEXT,before TEXT,after TEXT, PRIMARY KEY(batch,book));
CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY,file TEXT NOT NULL REFERENCES files(id),kind TEXT NOT NULL,
 state TEXT DEFAULT 'waiting',lease TEXT,expires INTEGER DEFAULT 0,result TEXT,attempts INTEGER DEFAULT 0);
CREATE UNIQUE INDEX IF NOT EXISTS active_job ON jobs(file,kind) WHERE state IN ('waiting','running');
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS reading(doc TEXT PRIMARY KEY,data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS outbox(id INTEGER PRIMARY KEY AUTOINCREMENT,book TEXT,base TEXT,patch TEXT);
CREATE TABLE IF NOT EXISTS conflicts(book TEXT, field TEXT, mine TEXT, theirs TEXT,PRIMARY KEY(book,field));
CREATE TABLE IF NOT EXISTS legacy(kind TEXT,key TEXT,data TEXT, PRIMARY KEY(kind,key));
CREATE TRIGGER IF NOT EXISTS new_book AFTER INSERT ON books BEGIN
 INSERT INTO log(book) VALUES(new.id); UPDATE books SET rev=last_insert_rowid() WHERE id=new.id;
END;
CREATE TRIGGER IF NOT EXISTS changed_book AFTER UPDATE OF meta ON books BEGIN
 INSERT INTO log(book) VALUES(new.id); UPDATE books SET rev=last_insert_rowid() WHERE id=new.id;
END;

CREATE TEMP TABLE IF NOT EXISTS seen(scan TEXT,fid TEXT PRIMARY KEY);
CREATE TEMP TABLE IF NOT EXISTS listing(path TEXT PRIMARY KEY,stamp TEXT,size INTEGER,mtime INTEGER);
CREATE INDEX IF NOT EXISTS temp.by_identity ON listing(stamp,size);
CREATE INDEX IF NOT EXISTS by_file_path ON files(path,present);
CREATE INDEX IF NOT EXISTS by_pending_edit ON outbox(book);
CREATE TABLE IF NOT EXISTS shelf_queue(name TEXT PRIMARY KEY, data TEXT);

-- The most recent batch is actionable. Completed rows also record the exact Git origin.
CREATE TABLE IF NOT EXISTS github_batches(
 id TEXT PRIMARY KEY, repo TEXT NOT NULL, revision TEXT NOT NULL, shelf TEXT NOT NULL, convert INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS github_items(
 batch TEXT NOT NULL REFERENCES github_batches(id), path TEXT NOT NULL, stem TEXT NOT NULL,
 blob TEXT NOT NULL, size INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'waiting',
 note TEXT, file TEXT REFERENCES files(id), reused INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(batch,path)
);
CREATE INDEX IF NOT EXISTS github_pending ON github_items(state) WHERE state IN ('waiting','running');
CREATE INDEX IF NOT EXISTS github_blobs ON github_items(blob) WHERE state='done';
CREATE INDEX IF NOT EXISTS github_groups ON github_items(batch,stem);
CREATE TABLE IF NOT EXISTS github_watches(
 batch TEXT PRIMARY KEY REFERENCES github_batches(id), url TEXT NOT NULL,
 due INTEGER NOT NULL, note TEXT NOT NULL DEFAULT '等待检查'
);
CREATE TABLE IF NOT EXISTS dav_links(
 file TEXT PRIMARY KEY REFERENCES files(id), original TEXT NOT NULL REFERENCES books(id),
 target TEXT NOT NULL REFERENCES books(id), missing TEXT NOT NULL UNIQUE REFERENCES files(id)
);
