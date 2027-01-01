-- AFQ1 section 160. The first raw stream retains its catalogue slot
-- independently of worker leases. Older descriptions carry neither field.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE TABLE atomfast.accounting_stream(
  area id24 NOT NULL CHECK(area NOT IN (decode(repeat('00',24),'hex'),decode(repeat('ff',24),'hex'))),
  stream_index smallint NOT NULL CHECK(stream_index BETWEEN 1 AND 64),
  inst id24 NOT NULL CHECK(inst<>area),
  stream bigint NOT NULL CHECK(stream BETWEEN 1 AND 4294967295),
  PRIMARY KEY(area,stream_index), UNIQUE(inst,stream)
);
REVOKE ALL ON atomfast.accounting_stream FROM PUBLIC;

-- Preserve the 0006 checks for clocks, configuration and canonical JSON.
CREATE OR REPLACE FUNCTION atomfast.publish_manifest(o manifest_object, content bytea) RETURNS int
LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE j jsonb; expected text; src jsonb; device text; board text; source_no numeric; initial numeric; area_hex text;
BEGIN
 IF length(content)<>o.total OR sha256(content)<>o.digest THEN RETURN 7; END IF;
 IF o.kind=10 THEN RETURN publish_clock(o,content); END IF;
 IF o.kind=7 THEN
   j:=convert_from(content,'UTF8')::jsonb;
   board:=j#>>'{origin_board,id}';device:=j#>>'{detector,id}';
   source_no:=(j->>'source')::u64;initial:=(j->>'config_revision')::u64;
   IF board IS NULL OR board !~ '^[0-9a-f]{12}$' OR device IS NULL OR device !~ '^[0-9a-f]{12}$'
     OR device IN ('000000000000','ffffffffffff') OR board IN ('000000000000','ffffffffffff')
     OR coalesce(initial,0)=0 OR coalesce(source_no,0)=0 THEN RETURN 7; END IF;
   expected:=format('{"channels":["flags","dose_msv","rate_usvh","pulses_2s","cps","battery_pct","temp_c"],"config_revision":"%s","detector":{"id":"%s","kind":"ble_mac"},"input_stream":null,"instance":"%s","kind":"raw","lineage":{"known":true,"predecessor":null,"rank":"1"},"location":null,"model":"AtomFast Plus2","origin_board":{"id":"%s","kind":"factory"},"source":"%s","stream":"1","units":["1","mSv","uSv/h","count","count/s","%%","degC"]}',initial,device,encode(o.inst,'hex'),board,source_no);
   IF j ? 'accounting_area' OR j ? 'accounting_index' THEN
     area_hex:=j->>'accounting_area';
     IF area_hex IS NULL OR area_hex !~ '^[0-9a-f]{48}$'
        OR area_hex IN (repeat('00',24),repeat('ff',24),encode(o.inst,'hex'))
        OR (j->>'accounting_index') IS DISTINCT FROM '1' THEN RETURN 7; END IF;
     expected:=format('{"accounting_area":"%s","accounting_index":"1",',area_hex)||substring(expected,2);
   END IF;
 ELSE
   expected:=format('{"enabled":true,"id":"1","instance":"%s","modes":["raw"],"period_ms":"2000","revision":"%s","source_revision":"1","stream":"1","type":"config","unit_profile":"metric"}',encode(o.inst,'hex'),o.rev);
 END IF;
 IF convert_to(expected,'UTF8')<>content THEN RETURN 7; END IF;
 IF area_hex IS NOT NULL THEN
   INSERT INTO accounting_stream(area,stream_index,inst,stream)
     VALUES(decode(area_hex,'hex'),1,o.inst,1) ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM accounting_stream c
       WHERE c.area=decode(area_hex,'hex') AND c.stream_index=1 AND c.inst=o.inst AND c.stream=1)
     THEN RETURN 4; END IF;
 END IF;
 IF o.kind=8 THEN
   SELECT convert_from(body,'UTF8')::jsonb INTO src FROM manifest_object
     WHERE inst=o.inst AND kind=7 AND rev=1 AND body IS NOT NULL FOR UPDATE;
   IF NOT FOUND THEN RETURN 3; END IF;
   source_no:=(src->>'source')::u64; initial:=(src->>'config_revision')::u64;
   IF o.rev<initial THEN RETURN 4; END IF;
   IF o.rev>initial AND NOT EXISTS(SELECT FROM manifest_object WHERE inst=o.inst AND kind=8 AND rev=initial AND body IS NOT NULL) THEN RETURN 3; END IF;
   IF EXISTS(SELECT FROM clock_segment WHERE inst=o.inst AND dictionary=o.dictionary) THEN RETURN 4; END IF;
   INSERT INTO raw_source VALUES(o.inst,1,1,source_no,o.rev,o.dictionary) ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM raw_source WHERE instance=o.inst AND stream=1 AND dictionary_revision=o.dictionary
      AND config_revision=o.rev AND source_id=source_no AND source_revision=1) THEN RETURN 4; END IF;
 END IF;
 UPDATE manifest_object SET body=content WHERE inst=o.inst AND kind=o.kind AND rev=o.rev;
 RETURN 1;
EXCEPTION WHEN data_exception OR check_violation THEN RETURN 7;
END $$;
REVOKE ALL ON FUNCTION atomfast.publish_manifest(atomfast.manifest_object,bytea) FROM PUBLIC;
COMMIT;
