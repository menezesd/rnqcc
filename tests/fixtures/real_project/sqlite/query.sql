.bail on
SELECT count(*),sum(id),sum(length(payload)) FROM data;
SELECT group_concat(id,',') FROM (SELECT id FROM data WHERE val LIKE 'VALUE%' ORDER BY val LIMIT 10);
SELECT hex(payload),val FROM data WHERE id=6000;
PRAGMA integrity_check;
