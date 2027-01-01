-- M1 profile. Preserve the original 0006 and 0010 checks for stream 1.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
ALTER TABLE manifest_object DROP CONSTRAINT manifest_object_check1,
 ADD CONSTRAINT manifest_kind_and_id CHECK ((kind=7 AND object_id IN (1,8))
 OR (kind=8 AND object_id=1) OR (kind=10 AND object_id>0));
-- Serialize first publication even if the two workers see different slots.
CREATE TABLE atomfast.source_origin(
 inst id24 PRIMARY KEY, area id24, board text NOT NULL
);
REVOKE ALL ON atomfast.source_origin FROM PUBLIC;
INSERT INTO source_origin
 SELECT inst,decode(j->>'accounting_area','hex'),j#>>'{origin_board,id}'
 FROM (SELECT inst,convert_from(body,'UTF8')::jsonb AS j FROM manifest_object
       WHERE kind=7 AND object_id=1 AND body IS NOT NULL) AS existing;
CREATE OR REPLACE FUNCTION atomfast.publish_clock(o manifest_object, content bytea) RETURNS int
LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE j jsonb; expected text; boot_id u64; tick u64; utc bigint; lo u64; hi u64;
 first_tick u64; last_tick u64; epoch_no u64; why text; origin text; err u64; drift u64;
BEGIN
 IF length(content)<>o.total OR sha256(content)<>o.digest THEN RETURN 7; END IF;
 j:=convert_from(content,'UTF8')::jsonb;
 boot_id:=(j->>'boot')::u64; tick:=(j->>'mono_us')::u64; utc:=(j->>'utc_us')::bigint;
 lo:=(j->>'valid_from_us')::u64; hi:=(j->>'valid_to_us')::u64;
 first_tick:=(j->>'segment_start_us')::u64; last_tick:=(j->>'segment_end_us')::u64;
 epoch_no:=(j->>'jump_epoch')::u64; why:=j->>'boundary_reason'; origin:=j->>'origin';
 err:=(j->>'anchor_error_us')::u64; drift:=(j->>'drift_ppm')::u64;
 IF (boot_id>0 AND lo<=tick AND tick<hi AND first_tick<=tick AND tick<last_tick
   AND epoch_no<=4294967295 AND drift<=4294967295 AND origin IN ('ntp','rtc','browser')
   AND ((epoch_no=0 AND first_tick=0 AND why='boot') OR (epoch_no>0 AND why IN ('step','discontinuity')))
   AND utc::numeric-err>=-9223372036854775808 AND utc::numeric+err<=9223372036854775807)
   IS NOT TRUE THEN RETURN 7; END IF;
 expected:=format('{"anchor_error_us":"%s","boot":"%s","boundary_reason":"%s","drift_ppm":"%s","id":"%s","instance":"%s","jump_epoch":"%s","model":"offset_us_v1","mono_us":"%s","origin":"%s","previous_epoch":%s,"quality":"%s","revision":"%s","segment_end_us":"%s","segment_start_us":"%s","type":"clock","utc_us":"%s","valid_from_us":"%s","valid_to_us":"%s"}',
   err,boot_id,why,drift,o.object_id,encode(o.inst,'hex'),epoch_no,tick,origin,
   CASE WHEN epoch_no=0 THEN 'null' ELSE format('"%s"',epoch_no-1) END,origin,o.rev,last_tick,first_tick,utc,lo,hi);
 IF convert_to(expected,'UTF8')<>content THEN RETURN 7; END IF;
 -- Serialize conflicting publications against the same immutable source.
 PERFORM 1 FROM manifest_object WHERE inst=o.inst AND kind=7 AND object_id=1 AND body IS NOT NULL FOR UPDATE;
 IF NOT FOUND THEN RETURN 3; END IF;
 IF EXISTS(SELECT FROM clock_segment c WHERE c.inst=o.inst AND c.boot_no=boot_id AND
    ((c.epoch<epoch_no AND c.end_us>first_tick) OR (c.epoch>epoch_no AND c.first_us<last_tick)
     OR (c.epoch=epoch_no AND (c.first_us,c.reason)<>(first_tick,why))))
 OR EXISTS(SELECT FROM raw_source WHERE instance=o.inst AND stream=1 AND dictionary_revision=o.dictionary)
 OR EXISTS(SELECT FROM clock_anchor WHERE instance=o.inst AND
    (dictionary_revision=o.dictionary OR (clock_id,clock_revision)=(o.object_id,o.rev))) THEN RETURN 4; END IF;
 INSERT INTO clock_anchor VALUES(o.inst,o.dictionary,boot_id,o.object_id,o.rev,tick,utc,
   greatest(lo,first_tick),least(hi,last_tick));
 INSERT INTO clock_segment VALUES(o.inst,o.dictionary,boot_id,epoch_no,first_tick,last_tick,why,err,drift);
 UPDATE manifest_object SET body=content WHERE inst=o.inst AND kind=10 AND rev=o.rev AND object_id=o.object_id;
 RETURN 1;
EXCEPTION WHEN data_exception OR check_violation THEN RETURN 7;
 WHEN unique_violation THEN RETURN 4;
END $$;
CREATE OR REPLACE FUNCTION atomfast.publish_manifest(o manifest_object, content bytea) RETURNS int
LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE j jsonb; expected text; src jsonb; device text; origin_board_id text; source_no numeric; initial numeric; area_hex text;
BEGIN
 IF length(content)<>o.total OR sha256(content)<>o.digest THEN RETURN 7; END IF;
 IF o.kind=10 THEN RETURN publish_clock(o,content); END IF;
 IF o.kind=7 AND o.object_id=8 THEN
   j:=convert_from(content,'UTF8')::jsonb;
   origin_board_id:=j#>>'{origin_board,id}';area_hex:=j->>'accounting_area';
   IF origin_board_id IS NULL OR origin_board_id !~ '^[0-9a-f]{12}$' OR origin_board_id IN ('000000000000','ffffffffffff')
     OR area_hex IS NULL OR area_hex !~ '^[0-9a-f]{48}$'
     OR area_hex IN (repeat('00',24),repeat('ff',24),encode(o.inst,'hex'))
     OR o.rev<>1 OR o.dictionary<>2 THEN RETURN 7; END IF;
   expected:=format('{"accounting_area":"%s","accounting_index":"2","channels":["code","reason","repeats","begin_us","end_us"],"config_revision":"1","detector":null,"input_stream":null,"instance":"%s","kind":"event","lineage":{"known":true,"predecessor":null,"rank":"1"},"location":null,"model":"M1","origin_board":{"id":"%s","kind":"factory"},"source":"8","stream":"8","units":["1","1","1","us","us"]}',area_hex,encode(o.inst,'hex'),origin_board_id);
 ELSIF o.kind=7 THEN
   j:=convert_from(content,'UTF8')::jsonb;
   origin_board_id:=j#>>'{origin_board,id}';device:=j#>>'{detector,id}';
   source_no:=(j->>'source')::u64;initial:=(j->>'config_revision')::u64;
   IF origin_board_id IS NULL OR origin_board_id !~ '^[0-9a-f]{12}$' OR device IS NULL OR device !~ '^[0-9a-f]{12}$'
     OR device IN ('000000000000','ffffffffffff') OR origin_board_id IN ('000000000000','ffffffffffff')
     OR coalesce(initial,0)=0 OR coalesce(source_no,0)=0 THEN RETURN 7; END IF;
   expected:=format('{"channels":["flags","dose_msv","rate_usvh","pulses_2s","cps","battery_pct","temp_c"],"config_revision":"%s","detector":{"id":"%s","kind":"ble_mac"},"input_stream":null,"instance":"%s","kind":"raw","lineage":{"known":true,"predecessor":null,"rank":"1"},"location":null,"model":"AtomFast Plus2","origin_board":{"id":"%s","kind":"factory"},"source":"%s","stream":"1","units":["1","mSv","uSv/h","count","count/s","%%","degC"]}',initial,device,encode(o.inst,'hex'),origin_board_id,source_no);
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
 IF o.kind=7 THEN
   INSERT INTO source_origin VALUES(o.inst,decode(area_hex,'hex'),origin_board_id)
    ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM source_origin x WHERE x.inst=o.inst AND x.board=origin_board_id
       AND x.area IS NOT DISTINCT FROM decode(area_hex,'hex')) THEN RETURN 4; END IF;
 END IF;
 IF area_hex IS NOT NULL THEN
   INSERT INTO accounting_stream(area,stream_index,inst,stream)
     VALUES(decode(area_hex,'hex'),CASE WHEN o.object_id=8 THEN 2 ELSE 1 END,o.inst,o.object_id) ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM accounting_stream c
       WHERE c.area=decode(area_hex,'hex') AND c.stream_index=(CASE WHEN o.object_id=8 THEN 2 ELSE 1 END) AND c.inst=o.inst AND c.stream=o.object_id)
     THEN RAISE EXCEPTION 'catalogue conflict' USING ERRCODE='P0400'; END IF;
 END IF;
 IF o.kind=8 THEN
   SELECT convert_from(body,'UTF8')::jsonb INTO src FROM manifest_object
     WHERE inst=o.inst AND kind=7 AND object_id=1 AND rev=1 AND body IS NOT NULL FOR UPDATE;
   IF NOT FOUND THEN RETURN 3; END IF;
   source_no:=(src->>'source')::u64; initial:=(src->>'config_revision')::u64;
   IF o.rev<initial THEN RETURN 4; END IF;
   IF o.rev>initial AND NOT EXISTS(SELECT FROM manifest_object WHERE inst=o.inst AND kind=8 AND rev=initial AND body IS NOT NULL) THEN RETURN 3; END IF;
   IF EXISTS(SELECT FROM clock_segment WHERE inst=o.inst AND dictionary=o.dictionary) THEN RETURN 4; END IF;
   INSERT INTO raw_source VALUES(o.inst,1,1,source_no,o.rev,o.dictionary) ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM raw_source WHERE instance=o.inst AND stream=1 AND dictionary_revision=o.dictionary
      AND config_revision=o.rev AND source_id=source_no AND source_revision=1) THEN RETURN 4; END IF;
 END IF;
 UPDATE manifest_object SET body=content WHERE inst=o.inst AND kind=o.kind AND rev=o.rev AND object_id=o.object_id;
 RETURN 1;
EXCEPTION WHEN SQLSTATE 'P0400' THEN RETURN 4;
 WHEN data_exception OR check_violation THEN RETURN 7;
END $$;
REVOKE ALL ON FUNCTION atomfast.publish_manifest(atomfast.manifest_object,bytea) FROM PUBLIC;
CREATE OR REPLACE FUNCTION atomfast.attest(token bytea,lane int,book bytea,dest bytea,g numeric,
 data bytea,num numeric,pin bytea) RETURNS boolean
 LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE e active_evidence; obj active_manifest;
BEGIN
 PERFORM 1 FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation) AND z.started=pg_postmaster_start_time()
 WHERE a.permit=token AND a.worker=lane AND t.principal=session_user AND t.journal=book FOR SHARE;
 IF NOT FOUND THEN RETURN false; END IF;
 IF length(data)<>192 OR num IS NULL OR num<>trunc(num) OR num<=0 OR length(pin)<>32 THEN RETURN false; END IF;
 IF get_byte(data,44) IN (7,8,10) THEN
   SELECT * INTO obj FROM active_manifest v WHERE v.signer=session_user AND v.permit=token
   AND v.worker=lane AND v.journal=book AND v.target=dest AND v.generation=g
   AND v.body=data AND v.deadline>clock_timestamp();
   IF NOT FOUND THEN RETURN false; END IF;
   IF obj.kind IN (8,10) AND NOT EXISTS(
     SELECT FROM manifest_receipt r JOIN active_manifest s USING(permit,worker,journal,target,generation,instance,kind,rev,object_id)
     WHERE r.permit=token AND r.worker=lane AND r.journal=book AND r.target=dest
     AND r.generation=g AND r.kind=7 AND r.object_id=1 AND r.instance=obj.instance AND r.ordinal<num AND r.evidence=s.body
   ) THEN RETURN false; END IF;
   IF EXISTS(SELECT FROM receipt r WHERE (r.permit,r.worker,r.journal,r.ordinal)=(token,lane,book,num)) THEN RETURN false; END IF;
   INSERT INTO manifest_receipt VALUES(token,lane,book,dest,g,obj.instance,obj.kind,obj.rev,num,pin,data,obj.object_id)
     ON CONFLICT DO NOTHING;
   RETURN EXISTS(SELECT FROM manifest_receipt r WHERE
      (r.permit,r.worker,r.journal,r.target,r.generation,r.evidence,r.ordinal)
      =(token,lane,book,dest,g,data,num));
 END IF;
 IF EXISTS(SELECT FROM manifest_receipt r WHERE (r.permit,r.worker,r.journal,r.ordinal)=(token,lane,book,num)) THEN RETURN false; END IF;
 SELECT * INTO e FROM active_evidence v WHERE v.signer=session_user AND v.permit=token
 AND v.worker=lane AND v.journal=book AND v.target=dest AND v.generation=g
 AND v.instance=substring(data,1,24) AND v.stream=le(data,48,4)
 AND v.seq=le(data,56,8) AND v.revision=le(data,52,4)
 AND v.body=data AND v.deadline>clock_timestamp();
 IF NOT FOUND OR num<>trunc(num) THEN RETURN false; END IF;
 IF e.revision>1 AND EXISTS(SELECT FROM clock_segment c WHERE c.inst=e.instance AND c.dictionary=le(data,24,8))
 AND NOT EXISTS(SELECT FROM manifest_receipt r JOIN active_manifest s USING(permit,worker,journal,target,generation,instance,kind,rev,object_id)
    WHERE r.permit=token AND r.worker=lane AND r.journal=book AND r.target=dest AND r.generation=g
      AND r.instance=e.instance AND r.kind=10 AND r.object_id=le(data,176,8) AND r.rev=le(data,184,8)
      AND r.ordinal<num AND r.evidence=s.body AND le(s.body,24,8)=le(data,24,8))
 THEN RETURN false; END IF;
 IF e.revision>1 AND NOT EXISTS(SELECT FROM receipt r WHERE
   (r.permit,r.worker,r.journal,r.instance,r.stream,r.seq,r.revision)
   =(token,lane,book,e.instance,e.stream,e.seq,e.revision-1) AND r.ordinal<num)
 THEN RETURN false; END IF;
 INSERT INTO receipt VALUES(token,lane,book,dest,g,e.instance,e.stream,e.seq,e.revision,num,pin,data)
 ON CONFLICT DO NOTHING;
 IF NOT EXISTS(SELECT FROM receipt r WHERE
  (r.permit,r.worker,r.journal,r.target,r.generation,r.evidence,r.ordinal)
  =(token,lane,book,dest,g,data,num)) THEN RETURN false; END IF;
 UPDATE witness_job SET state='recorded' WHERE
  (target,generation,instance,stream,seq,revision)=(dest,g,e.instance,e.stream,e.seq,e.revision);
 RETURN true;
END $$;
CREATE OR REPLACE FUNCTION atomfast.manifest_one(p bytea,i int,inspect_only boolean) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE oid_no numeric; n int; b bytea; ins bytea; k int; rev_no numeric; dr numeric; op int;
 sz numeric; part numeric; used int; hash bytea; chunk bytea; prior bytea;
 o manifest_object; full_body bytea; result int;
BEGIN
 n:=check_manifest(p);
 IF i IS NULL OR i NOT BETWEEN 0 AND n-1 OR inspect_only IS NULL THEN RAISE EXCEPTION 'index'; END IF;
 b:=substring(p,129+304*i,304);ins:=substring(b,1,24);
 oid_no:=le(b,48,8); dr:=le(b,24,8);k:=get_byte(b,44);op:=get_byte(b,45);rev_no:=le(b,56,8);
 sz:=le(b,64,4);part:=le(b,68,4);hash:=substring(b,73,32);
 IF dr=0 OR le(b,32,8)<>1 OR oid_no=0 OR (k=7 AND oid_no NOT IN (1,8)) OR (k=8 AND oid_no<>1) OR rev_no=0 OR (k=7 AND rev_no<>1)
   OR sz NOT BETWEEN 1 AND 65536 OR part*200>=sz THEN RETURN 7; END IF;
 used:=least(200,sz-part*200)::int;
 IF substring(b,105+used)<>decode(repeat('00',200-used),'hex') THEN RETURN 7; END IF;
 chunk:=substring(b,105,used);
 IF op=1 AND NOT inspect_only THEN
   INSERT INTO manifest_object VALUES(ins,k,rev_no,dr,hash,sz,NULL,oid_no) ON CONFLICT DO NOTHING;
 END IF;
 SELECT * INTO o FROM manifest_object WHERE inst=ins AND kind=k AND rev=rev_no AND object_id=oid_no FOR UPDATE;
 IF NOT FOUND THEN RETURN 8; END IF;
 IF (o.dictionary,o.digest,o.total)<>(dr,hash,sz) THEN RETURN 4; END IF;
 SELECT payload INTO prior FROM manifest_part WHERE inst=ins AND kind=k AND rev=rev_no AND object_id=oid_no AND idx=part;
 IF FOUND THEN
   IF prior<>chunk THEN RETURN 4; END IF;
 ELSIF op=3 OR inspect_only THEN RETURN 8;
 ELSE
   INSERT INTO manifest_part VALUES(ins,k,rev_no,part,chunk,oid_no);
 END IF;
 IF o.body IS NULL THEN
   IF op=3 OR inspect_only THEN RETURN 3; END IF;
   SELECT string_agg(payload,''::bytea ORDER BY idx) INTO full_body FROM manifest_part
     WHERE inst=ins AND kind=k AND rev=rev_no AND object_id=oid_no;
   IF length(full_body)<sz THEN RETURN 3; END IF;
   result:=publish_manifest(o,full_body);
   IF result=7 THEN RAISE EXCEPTION 'invalid object' USING ERRCODE='P0700'; END IF;
   IF result<>1 THEN RETURN result; END IF;
 ELSIF substring(o.body,1+part::int*200,used)<>chunk THEN RETURN 4;
 END IF;
 IF NOT inspect_only THEN
   INSERT INTO manifest_job VALUES(substring(p,1,24),le(p,96,8),ins,k,rev_no,oid_no) ON CONFLICT DO NOTHING;
 END IF;
 IF inspect_only AND EXISTS(
    SELECT FROM active_manifest v JOIN manifest_receipt r USING(permit,worker,journal,target,generation,instance,kind,rev,object_id)
    WHERE v.sender=session_user AND v.permit=substring(p,49,24) AND v.worker=get_byte(p,122)
      AND v.target=substring(p,1,24) AND v.generation=le(p,96,8)
      AND v.instance=ins AND v.kind=k AND v.rev=rev_no AND v.object_id=oid_no AND v.deadline>clock_timestamp()
      AND v.body=r.evidence
 ) THEN RETURN 2; END IF;
 RETURN 1;
EXCEPTION WHEN SQLSTATE 'P0700' THEN RETURN 7;
 WHEN lock_not_available OR deadlock_detected THEN RETURN 5;
END $$;
COMMIT;
