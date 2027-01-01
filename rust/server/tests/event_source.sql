-- Use only after isolated_pg::event_manifest.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
DO $$
DECLARE o manifest_object; i int; k int; b bytea; body_text text; ins text;
 area text; board text; rc int; expected int; first_id int; obj int;
BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' THEN RAISE EXCEPTION 'wrong fixture'; END IF;
 FOR i IN 1..8 LOOP
  ins:=repeat(to_hex(32+i),24);
  first_id:=CASE WHEN i%2=0 THEN 8 ELSE 1 END;
  FOR k IN 1..2 LOOP
   obj:=CASE WHEN k=1 THEN first_id ELSE 9-first_id END;
   SELECT convert_from(body,'UTF8') INTO STRICT body_text FROM manifest_object
    WHERE inst=decode(repeat('09',24),'hex') AND kind=7 AND object_id=obj;
   area:=repeat(to_hex(64+i+CASE WHEN i<=2 AND k=2 THEN 32 ELSE 0 END),24);
   board:=CASE WHEN i IN (3,4) AND k=2 THEN '020000000003' ELSE '020000000002' END;
   body_text:=replace(replace(replace(body_text,repeat('09',24),ins),repeat('15',24),area),'020000000002',board);
   IF i=5 AND k=2 THEN body_text:=replace(body_text,'"detector":null','"detector":{}'); END IF;
   IF i=7 AND k=2 THEN body_text:=replace(body_text,'"accounting_index":"2"','"accounting_index":"1"'); END IF;
   b:=convert_to(body_text,'UTF8');
   INSERT INTO manifest_object VALUES(decode(ins,'hex'),7,1,CASE WHEN obj=8 THEN 2 ELSE 73 END,sha256(b),length(b),NULL,obj) RETURNING * INTO o;
   rc:=publish_manifest(o,b);
   expected:=CASE WHEN k=1 THEN 1 WHEN i<=4 THEN 4 WHEN i IN (5,7) THEN 7 ELSE 1 END;
   IF rc IS DISTINCT FROM expected THEN RAISE EXCEPTION 'pair %, part %, got % expected %',i,k,rc,expected; END IF;
  END LOOP;
 END LOOP;
 IF (SELECT count(*) FROM accounting_stream)<>12 THEN RAISE EXCEPTION 'unexpected membership'; END IF;
END $$;
ROLLBACK;
