-- M1 first raw stream. Evidence covers the whole published object,
-- not an individual fragment. Only a separate active attester can record it.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE TABLE atomfast.manifest_receipt(
 permit id24 NOT NULL, worker smallint NOT NULL, journal id24 NOT NULL,
 target id24 NOT NULL, generation u64 NOT NULL, instance id24 NOT NULL,
 kind int NOT NULL, rev u64 NOT NULL, ordinal u64 NOT NULL CHECK(ordinal>0),
 head bytea NOT NULL CHECK(length(head)=32), evidence bytea NOT NULL CHECK(length(evidence)=192),
 PRIMARY KEY(permit,worker,instance,kind,rev),
 UNIQUE(permit,worker,journal,ordinal),
 FOREIGN KEY(permit,worker) REFERENCES attester ON DELETE CASCADE,
 FOREIGN KEY(target,generation,instance,kind,rev) REFERENCES manifest_job
);
CREATE VIEW atomfast.active_manifest AS
 SELECT a.principal AS sender,a.permit,a.worker,t.principal AS signer,t.journal,
 j.target,j.generation,j.inst AS instance,j.kind,j.rev,
 o.inst||pack(o.dictionary,8)||pack(1,8)||pack(0,4)||set_byte(decode('00010001','hex'),0,o.kind)
 ||pack(1,8)||pack(o.rev,8)||pack(length(o.body),4)||sha256(o.body)||decode(repeat('00',92),'hex') AS body,
 least(a.expires,t.expires) AS deadline
 FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation) AND z.started=pg_postmaster_start_time()
 JOIN scope s ON (a.principal,a.worker)=(s.principal,s.worker)
 JOIN manifest_job j ON (j.target,j.generation,j.inst)=(a.target,a.generation,s.instance)
 JOIN manifest_object o USING(inst,kind,rev)
 WHERE a.principal<>t.principal AND o.body IS NOT NULL AND o.digest=sha256(o.body);
-- Requeue published dependencies on site recovery, never old receipts.
CREATE FUNCTION atomfast.queue_manifests() RETURNS trigger LANGUAGE plpgsql
 SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 INSERT INTO manifest_job SELECT NEW.target,NEW.generation,inst,kind,rev
 FROM manifest_object WHERE body IS NOT NULL ON CONFLICT DO NOTHING;
 RETURN NEW;
END $$;
CREATE TRIGGER queue_manifests AFTER INSERT ON atomfast.site
 FOR EACH ROW EXECUTE FUNCTION atomfast.queue_manifests();
INSERT INTO manifest_job SELECT z.target,z.generation,o.inst,o.kind,o.rev
 FROM site z CROSS JOIN manifest_object o WHERE o.body IS NOT NULL ON CONFLICT DO NOTHING;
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
 IF get_byte(data,44) IN (7,8) THEN
   SELECT * INTO obj FROM active_manifest v WHERE v.signer=session_user AND v.permit=token
   AND v.worker=lane AND v.journal=book AND v.target=dest AND v.generation=g
   AND v.body=data AND v.deadline>clock_timestamp();
   IF NOT FOUND THEN RETURN false; END IF;
   IF obj.kind=8 AND NOT EXISTS(
     SELECT FROM manifest_receipt r JOIN active_manifest s USING(permit,worker,journal,target,generation,instance,kind,rev)
     WHERE r.permit=token AND r.worker=lane AND r.journal=book AND r.target=dest
     AND r.generation=g AND r.kind=7 AND r.instance=obj.instance AND r.ordinal<num AND r.evidence=s.body
   ) THEN RETURN false; END IF;
   IF EXISTS(SELECT FROM receipt r WHERE (r.permit,r.worker,r.journal,r.ordinal)=(token,lane,book,num)) THEN RETURN false; END IF;
   INSERT INTO manifest_receipt VALUES(token,lane,book,dest,g,obj.instance,obj.kind,obj.rev,num,pin,data)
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
 IF inspect_only AND EXISTS(
    SELECT FROM active_manifest v JOIN manifest_receipt r USING(permit,worker,journal,target,generation,instance,kind,rev)
    WHERE v.sender=session_user AND v.permit=substring(p,49,24) AND v.worker=get_byte(p,122)
      AND v.target=substring(p,1,24) AND v.generation=le(p,96,8)
      AND v.instance=ins AND v.kind=k AND v.rev=rev_no AND v.deadline>clock_timestamp()
      AND v.body=r.evidence
 ) THEN RETURN 2; END IF;
 RETURN 1;
EXCEPTION WHEN SQLSTATE 'P0700' THEN RETURN 7;
 WHEN lock_not_available OR deadlock_detected THEN RETURN 5;
END $$;

REVOKE ALL ON ALL ROUTINES IN SCHEMA atomfast FROM PUBLIC;
COMMIT;
