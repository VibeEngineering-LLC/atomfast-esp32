-- Run only in a fresh PostgreSQL 17 fixture after accept_fixture.sql.
BEGIN;
DO $$
DECLARE
 original bytea := decode(repeat('09',24),'hex');
 other_area bytea := decode(repeat('09',16)||repeat('ab',8),'hex');
 different bytea := decode(repeat('09',15)||'08'||repeat('ab',8),'hex');
BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' OR
    (SELECT count(*) FROM atomfast.scope WHERE instance=original) <> 2 THEN
   RAISE EXCEPTION 'wrong test fixture';
 END IF;
 DELETE FROM atomfast.scope WHERE instance=original;
 BEGIN
   INSERT INTO atomfast.scope VALUES('af_m1_probe',1,other_area);
   RAISE EXCEPTION 'a revoked prefix was reused by a different instance';
 EXCEPTION WHEN unique_violation THEN NULL;
 END;
 INSERT INTO atomfast.scope VALUES ('af_m1_probe',1,original),('af_m1_probe',0,original),
                                    ('af_m1_probe',0,different);
 BEGIN
   UPDATE atomfast.scope SET instance=other_area WHERE instance=different;
   RAISE EXCEPTION 'a different instance took a registered prefix by update';
 EXCEPTION WHEN unique_violation THEN NULL;
 END;
 IF (SELECT count(*) FROM atomfast.scope WHERE instance=original)<>2 OR
    (SELECT count(*) FROM atomfast.scope WHERE instance=different)<>1 THEN
   RAISE EXCEPTION 'expected two channels and a separate area';
 END IF;
END $$;
ROLLBACK;
