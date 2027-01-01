-- M1 profile 2. First locally installed raw stream, source and settings.
-- No network identity or secrets are inferred from the calling principal.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE TABLE atomfast.manifest_object(
 inst id24 NOT NULL, kind int NOT NULL CHECK(kind IN (7,8)), rev u64 NOT NULL,
 dictionary u64 NOT NULL, digest bytea NOT NULL CHECK(length(digest)=32),
 total int NOT NULL CHECK(total BETWEEN 1 AND 65536), body bytea,
 PRIMARY KEY(inst,kind,rev),
 CHECK(body IS NULL OR (length(body)=total AND sha256(body)=digest))
);
CREATE TABLE atomfast.manifest_part(
 inst id24 NOT NULL, kind int NOT NULL, rev u64 NOT NULL, idx int NOT NULL CHECK(idx BETWEEN 0 AND 327),
 payload bytea NOT NULL CHECK(length(payload) BETWEEN 1 AND 200),
 PRIMARY KEY(inst,kind,rev,idx),FOREIGN KEY(inst,kind,rev) REFERENCES manifest_object
);
CREATE TABLE atomfast.manifest_job(
 target id24 NOT NULL, generation u64 NOT NULL,
 inst id24 NOT NULL, kind int NOT NULL, rev u64 NOT NULL,
 PRIMARY KEY(target,generation,inst,kind,rev), FOREIGN KEY(inst,kind,rev) REFERENCES manifest_object
);
CREATE FUNCTION atomfast.check_manifest(p bytea) RETURNS int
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
   IF get_byte(p,off+44) NOT IN (7,8) OR get_byte(p,off+45) NOT IN (1,3)
     OR le(p,off+46,2)<>256 OR le(p,off+40,4)<>0 THEN RAISE EXCEPTION 'unsupported record'; END IF;
   inst:=substring(p,off+1,24);
   PERFORM 1 FROM scope WHERE principal=a.principal AND worker=a.worker AND instance=inst FOR SHARE;
   IF NOT FOUND THEN RAISE EXCEPTION 'instance outside grant' USING ERRCODE='42501'; END IF;
 END LOOP;
 RETURN n;
END $$;


-- Exact canonical profile. Rebuilding from typed scalars also rejects
-- duplicate keys, extra fields, escapes and alternate JSON spellings.
CREATE FUNCTION atomfast.publish_manifest(o manifest_object, content bytea) RETURNS int
LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE j jsonb; expected text; src jsonb; device text; board text; source_no numeric; initial numeric;
BEGIN
 IF length(content)<>o.total OR sha256(content)<>o.digest THEN RETURN 7; END IF;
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
     WHERE inst=o.inst AND kind=7 AND rev=1 AND body IS NOT NULL;
   IF NOT FOUND THEN RETURN 3; END IF;
   source_no:=(src->>'source')::u64; initial:=(src->>'config_revision')::u64;
   IF o.rev<initial THEN RETURN 4; END IF;
   IF o.rev>initial AND NOT EXISTS(SELECT FROM manifest_object WHERE inst=o.inst AND kind=8 AND rev=initial AND body IS NOT NULL) THEN RETURN 3; END IF;
   INSERT INTO raw_source VALUES(o.inst,1,1,source_no,o.rev,o.dictionary) ON CONFLICT DO NOTHING;
   IF NOT EXISTS(SELECT FROM raw_source WHERE instance=o.inst AND stream=1 AND dictionary_revision=o.dictionary
      AND config_revision=o.rev AND source_id=source_no AND source_revision=1) THEN RETURN 4; END IF;
 END IF;
 UPDATE manifest_object SET body=content WHERE inst=o.inst AND kind=o.kind AND rev=o.rev;
 RETURN 1;
EXCEPTION WHEN data_exception OR check_violation THEN RETURN 7;
END $$;

CREATE FUNCTION atomfast.manifest_one(p bytea,i int,inspect_only boolean) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE n int; b bytea; ins bytea; k int; rev_no numeric; dr numeric; op int;
 sz numeric; part numeric; used int; hash bytea; chunk bytea; prior bytea;
 o manifest_object; full_body bytea; result int;
BEGIN
 n:=check_manifest(p);
 IF i IS NULL OR i NOT BETWEEN 0 AND n-1 OR inspect_only IS NULL THEN RAISE EXCEPTION 'index'; END IF;
 b:=substring(p,129+304*i,304);ins:=substring(b,1,24);
 dr:=le(b,24,8);k:=get_byte(b,44);op:=get_byte(b,45);rev_no:=le(b,56,8);
 sz:=le(b,64,4);part:=le(b,68,4);hash:=substring(b,73,32);
 IF dr=0 OR le(b,32,8)<>1 OR le(b,48,8)<>1 OR rev_no=0 OR (k=7 AND rev_no<>1)
   OR sz NOT BETWEEN 1 AND 65536 OR part*200>=sz THEN RETURN 7; END IF;
 used:=least(200,sz-part*200)::int;
 IF substring(b,105+used)<>decode(repeat('00',200-used),'hex') THEN RETURN 7; END IF;
 chunk:=substring(b,105,used);
 IF op=1 AND NOT inspect_only THEN
   INSERT INTO manifest_object VALUES(ins,k,rev_no,dr,hash,sz,NULL) ON CONFLICT DO NOTHING;
 END IF;
 SELECT * INTO o FROM manifest_object WHERE inst=ins AND kind=k AND rev=rev_no FOR UPDATE;
 IF NOT FOUND THEN RETURN 8; END IF;
 IF (o.dictionary,o.digest,o.total)<>(dr,hash,sz) THEN RETURN 4; END IF;
 SELECT payload INTO prior FROM manifest_part WHERE inst=ins AND kind=k AND rev=rev_no AND idx=part;
 IF FOUND THEN
   IF prior<>chunk THEN RETURN 4; END IF;
 ELSIF op=3 OR inspect_only THEN RETURN 8;
 ELSE
   INSERT INTO manifest_part VALUES(ins,k,rev_no,part,chunk);
 END IF;
 IF o.body IS NULL THEN
   IF op=3 OR inspect_only THEN RETURN 3; END IF;
   SELECT string_agg(payload,''::bytea ORDER BY idx) INTO full_body FROM manifest_part
     WHERE inst=ins AND kind=k AND rev=rev_no;
   IF length(full_body)<sz THEN RETURN 3; END IF;
   result:=publish_manifest(o,full_body);
   IF result=7 THEN RAISE EXCEPTION 'invalid object' USING ERRCODE='P0700'; END IF;
   IF result<>1 THEN RETURN result; END IF;
 ELSIF substring(o.body,1+part::int*200,used)<>chunk THEN RETURN 4;
 END IF;
 IF NOT inspect_only THEN
   INSERT INTO manifest_job VALUES(substring(p,1,24),le(p,96,8),ins,k,rev_no) ON CONFLICT DO NOTHING;
 END IF;
 RETURN 1;
EXCEPTION WHEN SQLSTATE 'P0700' THEN RETURN 7;
 WHEN lock_not_available OR deadlock_detected THEN RETURN 5;
END $$;
CREATE OR REPLACE PROCEDURE atomfast.accept_batch(IN p bytea,OUT r bytea)
LANGUAGE plpgsql AS $$
DECLARE n int; codes int[]:='{}'; code int; off int; sz int; ident bytea;
BEGIN
 IF length(p)>=128 AND length(p)=128+get_byte(p,123)*304 THEN
   n:=atomfast.check_manifest(p);
   FOR i IN 0..n-1 LOOP
     codes[i+1]:=atomfast.manifest_one(p,i,false);
     COMMIT;
   END LOOP;
   PERFORM atomfast.check_manifest(p);
   sz:=128+n*64;
   r:=set_byte(substring(p,1,124),121,1)||set_byte(set_byte(decode('00000000','hex'),0,sz%256),1,sz/256);
   FOR i IN 0..n-1 LOOP
     off:=128+304*i;
     code:=codes[i+1];
     IF code=1 THEN
       code:=atomfast.manifest_one(p,i,true);
       IF code NOT IN (1,2) THEN RAISE EXCEPTION 'changed after commit'; END IF;
     END IF;
     ident:=substring(p,off+1,24)||decode('00000000','hex')||substring(p,off+49,8)
       ||decode('00000000','hex')||substring(p,off+57,8)||substring(p,off+69,4)
       ||decode('00000000','hex')||substring(p,off+45,2);
     r:=r||ident||set_byte(set_byte(set_byte(decode('000000000000','hex'),
       0,code),1,CASE WHEN code<=2 THEN 0 ELSE code END),2,i);
   END LOOP;
   RETURN;
 END IF;
 n:=atomfast.check_attempt(p);
 FOR i IN 0..n-1 LOOP
   codes[i+1]:=atomfast.accept_one(p,i,false);
   COMMIT;
 END LOOP;
 PERFORM atomfast.check_attempt(p);
 sz:=128+n*64;
 r:=set_byte(substring(p,1,124),121,1)||set_byte(set_byte(decode('00000000','hex'),0,sz%256),1,sz/256);
 FOR i IN 0..n-1 LOOP
   off:=128+176*i;
   code:=codes[i+1];
   IF code=1 THEN
     code:=atomfast.accept_one(p,i,true);
     IF code NOT IN (1,2) THEN RAISE EXCEPTION 'changed after commit'; END IF;
   END IF;
   ident:=substring(p,off+1,24)||substring(p,off+49,4)||substring(p,off+57,8)
     ||substring(p,off+53,4)||substring(p,off+33,8)||decode('0000000000000000','hex')
     ||substring(p,off+45,2);
   r:=r||ident||set_byte(set_byte(set_byte(decode('000000000000','hex'),
     0,code),1,CASE WHEN code<=2 THEN 0 ELSE code END),2,i);
 END LOOP;
END $$;

REVOKE ALL ON ALL ROUTINES IN SCHEMA atomfast FROM PUBLIC;
COMMIT;
