-- Isolated S1 fixture with an active grant. No journal or table changes.
BEGIN;
DO $$ BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' OR
    has_function_privilege('af_m1_probe',
      'atomfast.poll_loss(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric)','execute')
 THEN RAISE EXCEPTION 'wrong fixture or sender permissions'; END IF;
END $$;
SET LOCAL SESSION AUTHORIZATION af_witness_probe;
DO $$
DECLARE token bytea:=decode(repeat('07',24),'hex'); book bytea:=decode(repeat('08',24),'hex');
 dest bytea:=decode(repeat('01',24),'hex'); unknown_area bytea:=decode(repeat('55',24),'hex');
BEGIN
 IF atomfast.poll_loss(token,0,book,dest,5,6,unknown_area,1) IS DISTINCT FROM 0
 THEN RAISE EXCEPTION 'unregistered area'; END IF;
 BEGIN
   PERFORM atomfast.poll_loss(token,0,book,dest,5,7,unknown_area,1);
   RAISE EXCEPTION 'wrong binding accepted';
 EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
ROLLBACK;

BEGIN;
UPDATE atomfast.admission SET expires=clock_timestamp()-interval '1 minute' WHERE worker=0;
SET LOCAL SESSION AUTHORIZATION af_witness_probe;
DO $$ BEGIN
 BEGIN
   PERFORM atomfast.poll_loss(decode(repeat('07',24),'hex'),0,decode(repeat('08',24),'hex'),
     decode(repeat('01',24),'hex'),5,6,decode(repeat('15',24),'hex'),1);
   RAISE EXCEPTION 'expired grant accepted';
 EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
ROLLBACK;
