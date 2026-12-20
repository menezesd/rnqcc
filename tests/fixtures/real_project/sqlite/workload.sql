.bail on
CREATE TABLE t(id INTEGER PRIMARY KEY, category TEXT, value REAL, payload TEXT);
WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<2000)
INSERT INTO t SELECT n, printf('c%d',n%13), (n*n%997)/7.0, json_object('n',n,'even',n%2=0) FROM seq;
CREATE INDEX idx_cat ON t(category, value);
SELECT count(*), sum(id), round(sum(value),4), min(category), max(category) FROM t;
SELECT category, count(*), round(avg(value),3), sum(CAST(json_extract(payload,'$.even') AS INTEGER)) FROM t GROUP BY category ORDER BY category;
SELECT group_concat(id, ',') FROM (SELECT id FROM t WHERE category='c4' ORDER BY value DESC, id LIMIT 12);
SELECT id, row_number() OVER (PARTITION BY category ORDER BY value, id) AS rn FROM t WHERE id < 20 ORDER BY id;
BEGIN;
UPDATE t SET value = value + 1.5 WHERE id % 7 = 0;
DELETE FROM t WHERE id % 31 = 0;
COMMIT;
SELECT count(*), round(sum(value),3), sum(id) FROM t;
SELECT a.category, count(*), round(sum(a.value*b.value),3) FROM t a JOIN t b ON b.id=a.id+11 WHERE a.id<100 GROUP BY a.category ORDER BY 1;
PRAGMA integrity_check;
