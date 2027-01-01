-- Run after the two-lane S1 fixture. No permanent fixture changes.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
DO $$
DECLARE
 zone bytea:=decode(repeat('15',24),'hex');
 twin bytea:=decode(repeat('15',16)||repeat('ab',8),'hex');
 src bytea:=decode(repeat('09',24),'hex');
 other bytea:=decode(repeat('19',24),'hex');
BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' OR NOT EXISTS(
  SELECT FROM accounting_stream WHERE area=zone AND inst=src AND stream_index=1)
 THEN RAISE EXCEPTION 'wrong fixture'; END IF;
 BEGIN
   INSERT INTO accounting_stream VALUES(twin,1,other,1);
   RAISE EXCEPTION 'area prefix reused';
 EXCEPTION WHEN unique_violation THEN NULL; END;
 BEGIN
   INSERT INTO accounting_stream VALUES(zone,3,other,1);
   RAISE EXCEPTION 'another S1 owner';
 EXCEPTION WHEN unique_violation THEN NULL; END;
 BEGIN
   INSERT INTO scope VALUES('af_m1_probe',1,zone);
   RAISE EXCEPTION 'area became instance';
 EXCEPTION WHEN unique_violation THEN NULL; END;
 BEGIN
   INSERT INTO accounting_stream VALUES(src,1,other,1);
   RAISE EXCEPTION 'instance became area';
 EXCEPTION WHEN unique_violation THEN NULL; END;
 DELETE FROM accounting_stream WHERE area=zone;
 BEGIN
   INSERT INTO accounting_stream VALUES(twin,1,other,1);
   RAISE EXCEPTION 'deleted prefix reused';
 EXCEPTION WHEN unique_violation THEN NULL; END;
END $$;
ROLLBACK;
