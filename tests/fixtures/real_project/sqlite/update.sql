.bail on
BEGIN IMMEDIATE;
UPDATE data SET val=upper(val) WHERE id%17=0;
DELETE FROM data WHERE id%19=0;
INSERT INTO data VALUES(6000,'inserted',x'001122ff');
COMMIT;
