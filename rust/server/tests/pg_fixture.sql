-- Test-only interface fixture. Run once in an empty isolated database.
-- A single synthetic row and a controlled error after COMMIT. No grants,
-- witness, or real catalog. Never install this as a migration.
CREATE SCHEMA atomfast;
CREATE TABLE atomfast.observed (id bigint generated always as identity, bytes bytea);
CREATE PROCEDURE atomfast.accept_batch(IN p bytea, OUT r bytea)
LANGUAGE plpgsql AS $$
BEGIN
 IF length(p) <> 304 OR get_byte(p,123) <> 1 THEN RAISE EXCEPTION 'fixture expects one row'; END IF;
 INSERT INTO atomfast.observed(bytes) VALUES(p);
 COMMIT;
 IF get_byte(p,72)=99 THEN RAISE EXCEPTION 'fixture after commit'; END IF;
 RAISE NOTICE 'fixture stored';
 r := substring(p from 1 for 124) || decode('c0000000','hex')
   || substring(p from 129 for 24) || substring(p from 177 for 4)
   || substring(p from 185 for 8) || substring(p from 181 for 4)
   || substring(p from 161 for 8) || decode('0000000000000000','hex')
   || substring(p from 173 for 2) || decode('010000000000','hex');
 r := set_byte(r,121,1);
END $$;
