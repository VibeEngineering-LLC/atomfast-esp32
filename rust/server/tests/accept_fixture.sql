-- Test only. Isolated af_accept_09 after both migrations.
BEGIN;
DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='af_m1_probe') THEN CREATE ROLE af_m1_probe NOLOGIN; END IF; END $$;
GRANT USAGE ON SCHEMA atomfast TO af_m1_probe;
GRANT EXECUTE ON FUNCTION atomfast.check_attempt(bytea),atomfast.accept_one(bytea,int,boolean) TO af_m1_probe;
GRANT EXECUTE ON PROCEDURE atomfast.accept_batch(bytea) TO af_m1_probe;
INSERT INTO atomfast.site(target,generation,volume,attachment,process_id)
 VALUES(decode(repeat('01',24),'hex'),5,decode(repeat('0a',24),'hex'),7,decode(repeat('0b',24),'hex'));
INSERT INTO atomfast.admission VALUES('af_m1_probe',1,decode(repeat('01',24),'hex'),5,6,
 decode(repeat('02',24),'hex'),decode(repeat('03',24),'hex'),clock_timestamp()+interval '1 hour');
INSERT INTO atomfast.scope VALUES('af_m1_probe',1,decode(repeat('09',24),'hex'));
INSERT INTO atomfast.raw_source SELECT decode(repeat('09',24),'hex'),1,5,1,1,x
 FROM (VALUES(35184372088835),(35184372088836)) t(x);
INSERT INTO atomfast.clock_anchor VALUES(decode(repeat('09',24),'hex'),35184372088836,1,9,1,2000000,1700000002000000,0,4000000);
COMMIT;

-- Each test block starts at 10000 + 100*k. Abort before committing row k.
CREATE FUNCTION atomfast.fixture_cut() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.seq BETWEEN 10000 AND 16463 AND mod(NEW.seq,100)=trunc((NEW.seq-10000)/100) THEN
   RAISE EXCEPTION 'fixture cut';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER fixture_cut BEFORE INSERT ON atomfast.witness_job
 FOR EACH ROW EXECUTE FUNCTION atomfast.fixture_cut();
-- Isolated integration fixture only. Distinct identities on the test server.
DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='af_witness_probe') THEN CREATE ROLE af_witness_probe NOLOGIN; END IF; END $$;
GRANT USAGE ON SCHEMA atomfast TO af_witness_probe;
GRANT EXECUTE ON FUNCTION atomfast.attest(bytea,int,bytea,bytea,numeric,bytea,numeric,bytea),
 atomfast.can_attest(bytea,int,bytea,bytea,numeric),atomfast.pending(bytea,int,bytea) TO af_witness_probe;
INSERT INTO atomfast.attester VALUES(decode(repeat('03',24),'hex'),1,decode(repeat('08',24),'hex'),
 'af_witness_probe',clock_timestamp()+interval '1 hour');

INSERT INTO atomfast.admission VALUES('af_m1_probe',0,decode(repeat('01',24),'hex'),5,6,
 decode(repeat('02',24),'hex'),decode(repeat('07',24),'hex'),clock_timestamp()+interval '1 hour');
INSERT INTO atomfast.scope VALUES('af_m1_probe',0,decode(repeat('09',24),'hex'));
INSERT INTO atomfast.attester VALUES(decode(repeat('07',24),'hex'),0,decode(repeat('08',24),'hex'),
 'af_witness_probe',clock_timestamp()+interval '1 hour');
