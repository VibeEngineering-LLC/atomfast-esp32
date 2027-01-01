-- AFQ1 sections 160 and 196. Private staging only. No witness receipts.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE TABLE atomfast.loss_piece(
 target id24 NOT NULL,generation u64 NOT NULL,binding u64 NOT NULL,
 area id24 NOT NULL,revision u64 NOT NULL,kind smallint NOT NULL CHECK(kind IN (15,16,17)),
 object_id u64 NOT NULL,idx smallint NOT NULL,wire bytea NOT NULL CHECK(length(wire)=304),
 PRIMARY KEY(target,generation,binding,area,revision,kind,object_id,idx)
);
REVOKE ALL ON atomfast.loss_piece FROM PUBLIC;

CREATE OR REPLACE FUNCTION atomfast.check_manifest(p bytea) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE n int; a admission; request_id bytea; off int;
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
   IF get_byte(p,off+44) NOT IN (7,8,10,15,16,17) OR get_byte(p,off+45) NOT IN (1,3)
     OR le(p,off+46,2)<>256 OR le(p,off+40,4)<>0 THEN RAISE EXCEPTION 'unsupported record'; END IF;
   request_id:=substring(p,off+1,24);
   IF get_byte(p,off+44) IN (15,16,17) THEN
     -- S1 has one storage instance per area. Never use the area as the grant identity.
     PERFORM 1 FROM accounting_stream c JOIN scope s ON s.instance=c.inst
       JOIN source_origin x ON x.inst=c.inst AND x.area=c.area
       WHERE c.area=request_id AND s.principal=a.principal AND s.worker=a.worker
         AND NOT EXISTS (SELECT FROM accounting_stream other WHERE other.area=c.area AND other.inst<>c.inst)
       FOR SHARE OF c,s,x;
   ELSE
     PERFORM 1 FROM scope WHERE principal=a.principal AND worker=a.worker AND instance=request_id FOR SHARE;
   END IF;
   IF NOT FOUND THEN RAISE EXCEPTION 'instance outside grant' USING ERRCODE='42501'; END IF;
 END LOOP;
 RETURN n;
END $$;

CREATE FUNCTION atomfast.stage_loss(p bytea,b bytea,inspect_only boolean) RETURNS int
 LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE dest bytea:=substring(p,1,24); g numeric:=le(p,96,8); bound numeric:=le(p,104,8);
 zone bytea:=substring(b,1,24); rev numeric:=le(b,56,8); k int:=get_byte(b,44);
 obj numeric:=le(b,48,8); sz int:=le(b,64,4); part int:=le(b,68,4);
 raw bytea:=substring(b,105,least(200,sz-part*200)); h bytea:=substring(b,73,32);
 prior bytea; ctx bytea; owner_id bytea;
BEGIN
 IF (k=17 AND (sz<>72 OR obj>16)) OR (k=16 AND (sz<>64 OR obj>16317))
 OR (k=15 AND (sz<>2944 OR obj<>1)) OR (k<>15 AND sha256(raw)<>h) THEN RETURN 7; END IF;
 IF k=17 THEN
   IF le(raw,64,8)<>obj-1 OR (CASE WHEN substring(raw,1,24)=decode(repeat('00',24),'hex')
      THEN substring(raw,1,64)<>decode(repeat('00',64),'hex')
      ELSE le(raw,48,8)=0 OR le(raw,56,8)=0 OR le(raw,24,8)<>le(raw,56,8) END)
   THEN RETURN 7; END IF;
 END IF;
 IF k=15 AND part=0 AND (substring(raw,1,8)<>decode('4146513101000000','hex')
   OR substring(raw,9,24)<>zone OR le(raw,32,8)<>rev OR le(raw,192,8)>16317) THEN RETURN 7; END IF;
 -- Serialize both lanes even before the first piece exists.
 PERFORM pg_advisory_xact_lock(hashtextextended(encode(zone,'hex')||':'||rev::text,0));
 IF EXISTS(SELECT FROM loss_piece WHERE (target,generation,binding,area,revision)=(dest,g,bound,zone,rev)
   AND (le(wire,24,8)<>le(b,24,8) OR (kind=k AND object_id=obj AND substring(wire,73,32)<>h)))
 THEN RETURN 4; END IF;
 SELECT wire INTO prior FROM loss_piece WHERE (target,generation,binding,area,revision,kind,object_id,idx)
   =(dest,g,bound,zone,rev,k,obj,part);
 IF FOUND THEN
   IF prior<>set_byte(b,45,1) THEN RETURN 4; END IF;
   RETURN CASE WHEN k=15 THEN 3 ELSE 1 END;
 END IF;
 IF inspect_only OR get_byte(b,45)=3 THEN RETURN 8; END IF;
 IF k=16 THEN
   SELECT inst INTO owner_id FROM accounting_stream WHERE area=zone AND stream_index=le(raw,0,4)
    AND ((stream=8 AND (get_byte(raw,56)&1)=1) OR (stream=1 AND (get_byte(raw,56)&1)=0));
   IF NOT FOUND THEN RETURN 3; END IF;
   SELECT substring(wire,105,72) INTO ctx FROM loss_piece
    WHERE (target,generation,binding,area,revision,kind,object_id)=(dest,g,bound,zone,rev,17,1+get_byte(raw,47));
   IF NOT FOUND THEN RETURN 3; END IF;
   IF le(raw,48,8)<>0 AND le(ctx,48,8)=0 THEN RETURN 7; END IF;
 END IF;
 INSERT INTO loss_piece VALUES(dest,g,bound,zone,rev,k,obj,part,b);
 -- Summary remains pending until verified against catalogue and independent journal.
 RETURN CASE WHEN k=15 THEN 3 ELSE 1 END;
END $$;
REVOKE ALL ON FUNCTION atomfast.stage_loss(bytea,bytea,boolean) FROM PUBLIC;

-- Only the independently authenticated reader may retrieve untrusted pieces.
CREATE FUNCTION atomfast.loss_page(token bytea,lane int,book bytea,dest bytea,g numeric,
 bound numeric,zone bytea,rev numeric,after_kind int,after_id numeric,after_idx int)
 RETURNS TABLE(ord int,wire_hex text)
 LANGUAGE plpgsql SECURITY DEFINER STRICT SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE item record; n int:=0;
BEGIN
 IF NOT can_attest(token,lane,book,dest,g) THEN RETURN; END IF;
 PERFORM 1 FROM admission a JOIN scope s USING(principal,worker)
 JOIN accounting_stream c ON c.inst=s.instance JOIN source_origin x ON x.inst=c.inst AND x.area=c.area
 JOIN attester t USING(permit,worker)
 WHERE a.permit=token AND a.worker=lane AND a.binding=bound AND c.area=zone
 AND NOT EXISTS(SELECT FROM accounting_stream other WHERE other.area=c.area AND other.inst<>c.inst)
 FOR SHARE OF a,s,c,x,t;
 IF NOT FOUND THEN RETURN; END IF;
 FOR item IN SELECT wire FROM loss_piece
  WHERE (target,generation,binding,area,revision)=(dest,g,bound,zone,rev)
    AND (kind,object_id,idx)>(after_kind,after_id,after_idx)
  ORDER BY kind,object_id,idx LIMIT 16
 LOOP
   ord:=n; wire_hex:=encode(substring(item.wire,1,152),'hex'); RETURN NEXT;
   ord:=n+1; wire_hex:=encode(substring(item.wire,153,152),'hex'); RETURN NEXT;
   n:=n+2;
 END LOOP;
 IF NOT can_attest(token,lane,book,dest,g) THEN RAISE EXCEPTION 'expired grant'; END IF;
 ord:=n; wire_hex:='done'; RETURN NEXT;
END $$;
REVOKE ALL ON FUNCTION atomfast.loss_page(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,int,numeric,int) FROM PUBLIC;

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
 IF k IN (15,16,17) THEN
   RETURN stage_loss(p,b,inspect_only);
 END IF;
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
