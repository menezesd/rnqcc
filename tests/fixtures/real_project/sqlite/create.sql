.bail on
PRAGMA journal_mode=WAL;
CREATE TABLE data(id INTEGER PRIMARY KEY, val TEXT, payload BLOB);
WITH RECURSIVE s(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM s WHERE n<5000)
INSERT INTO data SELECT n, printf('value-%06d', n), zeroblob(n%73) FROM s;
CREATE INDEX idx_data_val ON data(val);
PRAGMA wal_checkpoint(TRUNCATE);
