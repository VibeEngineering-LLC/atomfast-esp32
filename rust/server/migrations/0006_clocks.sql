-- Upgrade the first-stream profile in place. Existing descriptions have id 1.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
ALTER TABLE manifest_receipt DROP CONSTRAINT manifest_receipt_target_generation_instance_kind_rev_fkey,
 DROP CONSTRAINT manifest_receipt_pkey, ADD COLUMN object_id u64 NOT NULL DEFAULT 1;
ALTER TABLE manifest_job DROP CONSTRAINT manifest_job_inst_kind_rev_fkey,
 DROP CONSTRAINT manifest_job_pkey, ADD COLUMN object_id u64 NOT NULL DEFAULT 1;
ALTER TABLE manifest_part DROP CONSTRAINT manifest_part_inst_kind_rev_fkey,
 DROP CONSTRAINT manifest_part_pkey, ADD COLUMN object_id u64 NOT NULL DEFAULT 1;
ALTER TABLE manifest_object DROP CONSTRAINT manifest_object_kind_check,
 DROP CONSTRAINT manifest_object_pkey, ADD COLUMN object_id u64 NOT NULL DEFAULT 1,
 ADD CHECK ((kind IN (7,8) AND object_id=1) OR (kind=10 AND object_id>0)),
 ADD PRIMARY KEY(inst,kind,rev,object_id);
ALTER TABLE manifest_part ADD PRIMARY KEY(inst,kind,rev,object_id,idx),
 ADD FOREIGN KEY(inst,kind,rev,object_id) REFERENCES manifest_object;
ALTER TABLE manifest_job ADD PRIMARY KEY(target,generation,inst,kind,rev,object_id),
 ADD FOREIGN KEY(inst,kind,rev,object_id) REFERENCES manifest_object;
ALTER TABLE manifest_receipt ADD PRIMARY KEY(permit,worker,instance,kind,rev,object_id),
 ADD FOREIGN KEY(target,generation,instance,kind,rev,object_id) REFERENCES manifest_job;

-- Keep the complete description. Anchor bounds in clock_anchor are the
-- intersection of the validity interval and the proven continuous segment.
CREATE TABLE atomfast.clock_segment(
 inst id24 NOT NULL, dictionary u64 NOT NULL, boot_no u64 NOT NULL,
 epoch bigint NOT NULL, first_us u64 NOT NULL, end_us u64 NOT NULL,
 reason text NOT NULL, uncertainty u64 NOT NULL, ppm bigint NOT NULL,
 PRIMARY KEY(inst,dictionary),
 FOREIGN KEY(inst,dictionary,boot_no) REFERENCES clock_anchor
);
CREATE FUNCTION atomfast.publish_clock(o manifest_object, content bytea) RETURNS int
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
 PERFORM 1 FROM manifest_object WHERE inst=o.inst AND kind=7 AND body IS NOT NULL FOR UPDATE;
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
CREATE OR REPLACE FUNCTION atomfast.check_manifest(p bytea) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE n int; a admission; inst bytea; off int;
BEGIN
 IF p IS NULL OR length(p)<128 THEN RAISE EXCEPTION 'short request'; END IF;
 n:=get_byte(p,123);
 IF n NOT BETWEEN 1 AND 64 OR length(p)<>128+304*n OR le(p,124,4)<>length(p)
    OR le(p,120,2)<>2 THEN RAISE EXCEPTION 'invalid envelope'; END IF;
 PERFORM 1 FROM site WHERE target=substring(p,1,24) AND generation=le(p,96,8)
   AND started=pg_postmaster_start_time() FOR SHARE;
 IF NOT FOUND THEN RAISE EXCEPTION 'site not armed' USING ERRCODE='42501'; END IF;
 SELECT * INTO a FROM admission WHERE principal=session_user AND worker=get_byte(p,122) FOR SHARE;
 IF NOT FOUND OR a.target<>substring(p,1,24) OR a.session_id<>substring(p,25,24)
    OR a.permit<>substring(p,49,24) OR a.generation<>le(p,96,8)
    OR a.binding<>le(p,104,8) OR a.expires<=clock_timestamp() THEN
    RAISE EXCEPTION 'inactive grant' USING ERRCODE='42501';
 END IF;
 FOR i IN 0..n-1 LOOP
   off:=128+304*i;
   IF get_byte(p,off+44) NOT IN (7,8,10) OR get_byte(p,off+45) NOT IN (1,3)
     OR le(p,off+46,2)<>256 OR le(p,off+40,4)<>0 THEN RAISE EXCEPTION 'unsupported record'; END IF;
   inst:=substring(p,off+1,24);
   PERFORM 1 FROM scope WHERE principal=a.principal AND worker=a.worker AND instance=inst FOR SHARE;
   IF NOT FOUND THEN RAISE EXCEPTION 'instance outside grant' USING ERRCODE='42501'; END IF;
 END LOOP;
 RETURN n;
END $$;


-- Exact canonical profile. Rebuilding from typed scalars also rejects
-- duplicate keys, extra fields, escapes and alternate JSON spellings.
CREATE OR REPLACE FUNCTION atomfast.publish_manifest(o manifest_object, content bytea) RETURNS int
LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE j jsonb; expected text; src jsonb; device text; board text; source_no numeric; initial numeric;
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
 ELSE
   expected:=format('{"enabled":true,"id":"1","instance":"%s","modes":["raw"],"period_ms":"2000","revision":"%s","source_revision":"1","stream":"1","type":"config","unit_profile":"metric"}',encode(o.inst,'hex'),o.rev);
 END IF;
 IF convert_to(expected,'UTF8')<>content THEN RETURN 7; END IF;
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

CREATE OR REPLACE VIEW atomfast.active_manifest AS
 SELECT a.principal AS sender,a.permit,a.worker,t.principal AS signer,t.journal,
 j.target,j.generation,j.inst AS instance,j.kind,j.rev,
 o.inst||pack(o.dictionary,8)||pack(1,8)||pack(0,4)||set_byte(decode('00010001','hex'),0,o.kind)
 ||pack(o.object_id,8)||pack(o.rev,8)||pack(length(o.body),4)||sha256(o.body)||decode(repeat('00',92),'hex') AS body,
 least(a.expires,t.expires) AS deadline,j.object_id
 FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation) AND z.started=pg_postmaster_start_time()
 JOIN scope s ON (a.principal,a.worker)=(s.principal,s.worker)
 JOIN manifest_job j ON (j.target,j.generation,j.inst)=(a.target,a.generation,s.instance)
 JOIN manifest_object o USING(inst,kind,rev,object_id)
 WHERE a.principal<>t.principal AND o.body IS NOT NULL AND o.digest=sha256(o.body);
-- Requeue published dependencies on site recovery, never old receipts.
CREATE OR REPLACE FUNCTION atomfast.queue_manifests() RETURNS trigger LANGUAGE plpgsql
 SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 INSERT INTO manifest_job SELECT NEW.target,NEW.generation,inst,kind,rev,object_id
 FROM manifest_object WHERE body IS NOT NULL ON CONFLICT DO NOTHING;
 RETURN NEW;
END $$;
CREATE OR REPLACE FUNCTION atomfast.accept_one(p bytea,idx int,inspect_only boolean) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE
 n int; b bytea; s bytea; ins bytea; st bigint; q numeric; rev bigint; prev bigint;
 dr numeric; sr numeric; op int; qual int; t numeric; boot_no numeric; m numeric; ord numeric;
 basis clock_segment; radius numeric; cur bigint; prior raw_version; src raw_source; anchor clock_anchor; clash boolean:=false;
 dose numeric; rate numeric;
BEGIN
 n:=check_attempt(p);
 IF idx IS NULL OR idx NOT BETWEEN 0 AND n-1 OR inspect_only IS NULL THEN RAISE EXCEPTION 'index'; END IF;
 b:=substring(p,129+idx*176,176); s:=substring(b,49,128);
 ins:=substring(b,1,24); dr:=le(b,24,8); sr:=le(b,32,8); prev:=le(b,40,4); op:=get_byte(b,45);
 st:=le(s,0,4); rev:=le(s,4,4); q:=le(s,8,8); ord:=le(s,16,8);
 boot_no:=le(s,24,8); m:=le(s,32,8); qual:=get_byte(s,60); t:=le(s,40,8);
 IF t>=9223372036854775808 THEN t:=t-18446744073709551616; END IF;
 IF st=0 OR q=0 OR dr=0 OR sr=0 OR rev<>prev+1 OR (op=1 AND prev<>0)
   OR (op=2 AND prev=0) OR qual>4 OR get_byte(s,61)>1 OR le(s,62,2)<>64
   OR le(s,56,4)<>(qual<>0)::int OR (qual=0 AND t<>0)
   OR le(s,77,3)<>0 OR substring(s,113,16)<>decode(repeat('00',16),'hex') THEN RETURN 7; END IF;
 IF get_byte(s,61)=1 THEN
   -- Non-negative finite binary32 including signed zero. Rate <= 1000.
   dose:=le(s,65,4); rate:=le(s,69,4);
   IF (dose>=2139095040 AND dose<>2147483648) OR
      (rate>1148846080 AND rate<>2147483648) THEN RETURN 7; END IF;
 END IF;
 IF qual=0 THEN t:=NULL; END IF;
 SELECT latest INTO cur FROM registration WHERE (instance,stream,seq)=(ins,st,q) FOR UPDATE;
 IF NOT FOUND AND (op=3 OR inspect_only) THEN RETURN 8; END IF;
 IF cur IS NULL AND rev=1 THEN
   INSERT INTO registration VALUES(ins,st,q,1) ON CONFLICT DO NOTHING;
   IF FOUND THEN cur:=0;
   ELSE SELECT latest INTO STRICT cur FROM registration WHERE (instance,stream,seq)=(ins,st,q) FOR UPDATE;
   END IF;
 END IF;
 IF cur>=rev THEN
   SELECT * INTO STRICT prior FROM raw_version WHERE (instance,stream,seq,revision)=(ins,st,q,rev);
   IF prior.slot=s AND prior.dictionary_revision=dr AND prior.source_revision=sr THEN
     IF inspect_only AND EXISTS(
       SELECT FROM active_evidence x JOIN receipt r
        USING(permit,worker,journal,target,generation,instance,stream,seq,revision)
       WHERE x.sender=session_user AND x.permit=substring(p,49,24)
         AND x.worker=get_byte(p,122) AND x.deadline>clock_timestamp()
         AND (x.instance,x.stream,x.seq,x.revision)=(ins,st,q,rev) AND x.body=r.evidence
     ) THEN RETURN 2; END IF;
     RETURN 1;
   END IF;
   clash:=true;
 ELSIF op=3 OR inspect_only THEN RETURN 8;
 ELSIF cur IS NULL OR cur<>prev THEN RETURN 3;
 END IF;
 IF NOT clash THEN
   SELECT * INTO basis FROM clock_segment WHERE inst=ins AND dictionary=dr;
   IF FOUND THEN
     IF rev=1 OR st<>1 OR basis.boot_no<>boot_no THEN RAISE SQLSTATE 'P0700'; END IF;
     -- A clock has no config field. Take the source from the actual previous
     -- version and bind this dictionary only after validating the correction.
     SELECT s0.* INTO src FROM raw_version v JOIN raw_source s0 USING(instance,stream,dictionary_revision)
       WHERE (v.instance,v.stream,v.seq,v.revision)=(ins,st,q,prev);
   ELSE
     SELECT * INTO src FROM raw_source WHERE (instance,stream,dictionary_revision)=(ins,st,dr);
   END IF;
   IF NOT FOUND THEN RAISE SQLSTATE 'P0300'; END IF;
   IF src.source_revision<>sr OR src.source_id<>le(s,88,8) OR src.config_revision<>le(s,48,8)
      THEN RAISE SQLSTATE 'P0700'; END IF;
   IF rev>1 THEN
     SELECT * INTO STRICT prior FROM raw_version WHERE (instance,stream,seq,revision)=(ins,st,q,prev);
     clash:=prior.source_revision<>sr OR substring(prior.slot,9,32)<>substring(s,9,32)
       OR substring(prior.slot,49,8)<>substring(s,49,8) OR substring(prior.slot,62)<>substring(s,62);
     IF NOT clash THEN
       SELECT * INTO anchor FROM clock_anchor WHERE (instance,dictionary_revision,boot)=(ins,dr,boot_no);
       IF NOT FOUND OR ord=0 THEN RETURN 3; END IF;
       IF basis.inst IS NOT NULL THEN
         radius:=basis.uncertainty+div(abs(m-anchor.mono_us)*basis.ppm+999999,1000000);
         IF t-radius < -9223372036854775808 OR t+radius > 9223372036854775807 THEN RETURN 7; END IF;
       END IF;
       IF m<anchor.valid_from OR m>=anchor.valid_to OR qual<>4
         OR t<>anchor.utc_us::numeric+m-anchor.mono_us THEN RETURN 7; END IF;
     END IF;
   END IF;
 END IF;
 IF clash THEN
   IF NOT inspect_only THEN
     INSERT INTO conflict(instance,stream,seq,existing,proposed)
     VALUES(ins,st,q,least(cur,rev),b) ON CONFLICT DO NOTHING;
   END IF;
   RETURN 4;
 END IF;
 IF basis.inst IS NOT NULL THEN
   INSERT INTO raw_source VALUES(ins,st,sr,src.source_id,src.config_revision,dr) ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM raw_source z WHERE (z.instance,z.stream,z.dictionary_revision)=(ins,st,dr)
     AND (z.source_revision,z.source_id,z.config_revision)=(sr,src.source_id,src.config_revision)) THEN RETURN 4; END IF;
 END IF;
 INSERT INTO raw_version VALUES(ins,st,q,rev,prev,dr,sr,ord,boot_no,m,t,qual,
    anchor.clock_id,anchor.clock_revision,s);
 UPDATE registration SET latest=rev WHERE (instance,stream,seq)=(ins,st,q);
 INSERT INTO witness_job(target,generation,instance,stream,seq,revision,operation)
 VALUES(substring(p,1,24),le(p,96,8),ins,st,q,rev,op);
 RETURN 1;
EXCEPTION
 WHEN SQLSTATE 'P0300' THEN RETURN 3;
 WHEN SQLSTATE 'P0700' THEN RETURN 7;
 WHEN lock_not_available OR deadlock_detected THEN RETURN 5;
END $$;

CREATE OR REPLACE FUNCTION atomfast.pending(token bytea,lane int,book bytea) RETURNS TABLE(
 target bytea,generation numeric,body bytea)
 LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
 SELECT q.target,q.generation,q.body FROM (
 SELECT e.target,e.generation,e.body,e.instance,0 AS priority,e.kind AS stream,e.rev AS seq,0 AS revision
 FROM active_manifest e
 WHERE e.signer=session_user AND e.permit=token AND e.worker=lane AND e.journal=book
 AND e.deadline>clock_timestamp() AND NOT EXISTS(
 SELECT FROM manifest_receipt r WHERE (r.permit,r.worker,r.journal,r.target,r.generation,r.evidence)
 =(e.permit,e.worker,e.journal,e.target,e.generation,e.body))
 UNION ALL
 SELECT e.target,e.generation,e.body,e.instance,1,e.stream,e.seq,e.revision FROM active_evidence e
 WHERE e.signer=session_user AND e.permit=token AND e.worker=lane AND e.journal=book
 AND e.deadline>clock_timestamp() AND NOT EXISTS(
 SELECT FROM receipt r WHERE (r.permit,r.worker,r.journal,r.target,r.generation,r.instance,r.stream,r.seq,r.revision,r.evidence)
 =(e.permit,e.worker,e.journal,e.target,e.generation,e.instance,e.stream,e.seq,e.revision,e.body))
 ) q ORDER BY q.priority,q.instance,q.stream,q.seq,q.revision LIMIT 64
$$;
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
     AND r.generation=g AND r.kind=7 AND r.instance=obj.instance AND r.ordinal<num AND r.evidence=s.body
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
 IF dr=0 OR le(b,32,8)<>1 OR oid_no=0 OR (k<>10 AND oid_no<>1) OR rev_no=0 OR (k=7 AND rev_no<>1)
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

REVOKE ALL ON ALL ROUTINES IN SCHEMA atomfast FROM PUBLIC;
COMMIT;
