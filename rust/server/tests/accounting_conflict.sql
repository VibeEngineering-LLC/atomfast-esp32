-- PostgreSQL 17 isolated fixture after journal_rebuilds_postgres.
BEGIN;
SELECT encode(body,'hex') AS a FROM atomfast.accounting_latest WHERE stream_index=1 \gset
SELECT encode(body,'hex') AS b FROM atomfast.accounting_latest WHERE stream_index=2 \gset
SELECT set_config('fixture.first', :'a',true),set_config('fixture.second', :'b',true);
SET LOCAL SESSION AUTHORIZATION af_witness_probe;
DO $$
DECLARE
 a bytea:=decode(current_setting('fixture.first'),'hex');
 b bytea:=decode(current_setting('fixture.second'),'hex');
 permit bytea:=decode(repeat('07',24),'hex');
 book bytea:=decode(repeat('08',24),'hex');
 dest bytea:=decode(repeat('01',24),'hex');
BEGIN
 IF atomfast.restore_accounting(permit,0,book,dest,5,6,permit,ARRAY[a,b]) IS DISTINCT FROM 2
 THEN RAISE EXCEPTION 'correct replay refused'; END IF;
 IF atomfast.restore_accounting(permit,0,book,dest,5,6,permit,ARRAY[set_byte(a,29,3),set_byte(b,1,12)]) IS DISTINCT FROM 0
 THEN RAISE EXCEPTION 'unrelated source accepted'; END IF;
 BEGIN
  PERFORM atomfast.restore_accounting(permit,0,book,dest,5,6,permit,ARRAY[set_byte(a,29,1)]);
  RAISE EXCEPTION 'stale revision accepted';
 EXCEPTION WHEN raise_exception THEN
  IF SQLERRM<>'inconsistent accounting projection' THEN RAISE; END IF;
 END;
 BEGIN
  PERFORM atomfast.restore_accounting(permit,0,book,dest,5,6,permit,ARRAY[set_byte(a,29,3),set_byte(b,46,0)]);
  RAISE EXCEPTION 'substitution accepted';
 EXCEPTION WHEN raise_exception THEN
  IF SQLERRM<>'inconsistent accounting projection' THEN RAISE; END IF;
 END;
 IF atomfast.restore_accounting(permit,0,book,dest,5,6,permit,ARRAY[a,b]) IS DISTINCT FROM 2
 THEN RAISE EXCEPTION 'partial write'; END IF;
END $$;
ROLLBACK;
