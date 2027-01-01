-- Profile 2, ordinary raw packets. Outcome 2 requires an active attester receipt.
BEGIN;
SET LOCAL search_path = pg_catalog, atomfast, pg_temp;
CREATE FUNCTION atomfast.le(b bytea,i int,n int) RETURNS numeric
LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $$
DECLARE x numeric:=0;
BEGIN
 FOR j IN REVERSE i+n-1..i LOOP x:=x*256+get_byte(b,j); END LOOP;
 RETURN x;
END $$;

-- Provisioned by the controller for a single active grant only. The
-- attester is a separate principal. No relation is writable by the sender.
CREATE TABLE atomfast.attester (
 permit id24 NOT NULL, worker smallint NOT NULL, journal id24 NOT NULL,
 principal name NOT NULL, expires timestamptz NOT NULL,
 PRIMARY KEY(permit,worker),
 FOREIGN KEY(permit,worker) REFERENCES admission(permit,worker) ON DELETE CASCADE
);
CREATE TABLE atomfast.receipt (
 permit id24 NOT NULL, worker smallint NOT NULL, journal id24 NOT NULL,
 target id24 NOT NULL, generation u64 NOT NULL, instance id24 NOT NULL,
 stream bigint NOT NULL, seq u64 NOT NULL, revision bigint NOT NULL,
 ordinal u64 NOT NULL CHECK(ordinal>0), head bytea NOT NULL CHECK(length(head)=32),
 evidence bytea NOT NULL CHECK(length(evidence)=192),
 PRIMARY KEY(permit,worker,instance,stream,seq,revision),
 UNIQUE(permit,worker,journal,ordinal),
 FOREIGN KEY(permit,worker) REFERENCES attester ON DELETE CASCADE,
 FOREIGN KEY(target,generation,instance,stream,seq,revision) REFERENCES witness_job
);
CREATE FUNCTION atomfast.pack(x numeric,n int) RETURNS bytea
LANGUAGE plpgsql IMMUTABLE STRICT AS $$
DECLARE b bytea:=decode(repeat('00',n),'hex');
BEGIN
 IF n NOT IN (4,8) OR x<0 OR x<>trunc(x) THEN RAISE EXCEPTION 'invalid counter'; END IF;
 FOR i IN 0..n-1 LOOP b:=set_byte(b,i,mod(x,256)::int);x:=div(x,256);END LOOP;
 IF x<>0 THEN RAISE EXCEPTION 'overflow';END IF;
 RETURN b;
END $$;
-- Reconstruct the exact insert/correction prefix and append clock evidence.
CREATE VIEW atomfast.evidence AS
 SELECT w.target,w.generation,v.instance,v.stream,v.seq,v.revision,
 v.instance||pack(v.dictionary_revision,8)||pack(v.source_revision,8)||pack(v.previous,4)
 ||set_byte(decode('01008000','hex'),1,w.operation)||v.slot
 ||pack(coalesce(v.clock_id,0),8)||pack(coalesce(v.clock_revision,0),8) AS body
 FROM witness_job w JOIN raw_version v USING(instance,stream,seq,revision)
 WHERE w.operation=CASE WHEN v.revision=1 THEN 1 ELSE 2 END;
CREATE VIEW atomfast.active_evidence AS
 SELECT a.principal AS sender,a.permit,a.worker,t.principal AS signer,t.journal,
   e.*,least(a.expires,t.expires) AS deadline
 FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation) AND z.started=pg_postmaster_start_time()
 JOIN scope s ON (a.principal,a.worker)=(s.principal,s.worker)
 JOIN evidence e ON (e.target,e.generation,e.instance)=(a.target,a.generation,s.instance)
 WHERE a.principal<>t.principal;
CREATE FUNCTION atomfast.can_attest(token bytea,lane int,book bytea,dest bytea,g numeric)
 RETURNS boolean LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
 SELECT EXISTS(SELECT FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation) AND z.started=pg_postmaster_start_time()
 WHERE t.principal=session_user AND t.principal<>a.principal
 AND a.permit=token AND a.worker=lane AND t.journal=book AND a.target=dest AND a.generation=g
 AND least(a.expires,t.expires)>clock_timestamp())
$$;
CREATE FUNCTION atomfast.pending(token bytea,lane int,book bytea) RETURNS TABLE(
 target bytea,generation numeric,body bytea)
 LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
 SELECT e.target,e.generation,e.body FROM active_evidence e
 WHERE e.signer=session_user AND e.permit=token AND e.worker=lane AND e.journal=book
 AND e.deadline>clock_timestamp() AND NOT EXISTS(
 SELECT FROM receipt r WHERE (r.permit,r.worker,r.journal,r.target,r.generation,r.instance,r.stream,r.seq,r.revision,r.evidence)
 =(e.permit,e.worker,e.journal,e.target,e.generation,e.instance,e.stream,e.seq,e.revision,e.body))
 ORDER BY e.instance,e.stream,e.seq,e.revision LIMIT 64
$$;
-- Only the independently authorized journal owner can submit a readback
-- after durable append. Recheck the full version and binding at that point.
CREATE FUNCTION atomfast.attest(token bytea,lane int,book bytea,dest bytea,g numeric,
 data bytea,num numeric,pin bytea) RETURNS boolean
 LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE e active_evidence;
BEGIN
 PERFORM 1 FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation) AND z.started=pg_postmaster_start_time()
 WHERE a.permit=token AND a.worker=lane AND t.principal=session_user AND t.journal=book FOR SHARE;
 IF NOT FOUND THEN RETURN false; END IF;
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

-- All externally callable helpers validate the complete envelope and the
-- current lease. Hold its shared lock through each individual commit.
CREATE FUNCTION atomfast.check_attempt(p bytea) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE n int; a admission; inst bytea; off int;
BEGIN
 IF p IS NULL OR length(p)<128 THEN RAISE EXCEPTION 'short request'; END IF;
 n:=get_byte(p,123);
 IF n NOT BETWEEN 1 AND 64 OR length(p)<>128+176*n OR le(p,124,4)<>length(p)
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
   off:=128+176*i;
   IF get_byte(p,off+44)<>1 OR get_byte(p,off+45) NOT BETWEEN 1 AND 3
     OR le(p,off+46,2)<>128 THEN RAISE EXCEPTION 'unsupported record'; END IF;
   inst:=substring(p,off+1,24);
   PERFORM 1 FROM scope WHERE principal=a.principal AND worker=a.worker AND instance=inst FOR SHARE;
   IF NOT FOUND THEN RAISE EXCEPTION 'instance outside grant' USING ERRCODE='42501'; END IF;
 END LOOP;
 RETURN n;
END $$;

CREATE FUNCTION atomfast.accept_one(p bytea,idx int,inspect_only boolean) RETURNS int
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE
 n int; b bytea; s bytea; ins bytea; st bigint; q numeric; rev bigint; prev bigint;
 dr numeric; sr numeric; op int; qual int; t numeric; boot_no numeric; m numeric; ord numeric;
 cur bigint; prior raw_version; src raw_source; anchor clock_anchor; clash boolean:=false;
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
   SELECT * INTO src FROM raw_source WHERE (instance,stream,dictionary_revision)=(ins,st,dr);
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

-- Deliberately invoker rights, no procedure SET clause. One top-level CALL.
CREATE PROCEDURE atomfast.accept_batch(IN p bytea,OUT r bytea)
LANGUAGE plpgsql AS $$
DECLARE n int; codes int[]:='{}'; code int; off int; sz int; ident bytea;
BEGIN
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
-- Supervisor-only endpoints. Never grant these to data senders, service
-- accounts or attesters. The external controller checks fencing and review.
CREATE FUNCTION atomfast.close_site(dest bytea,g numeric,vol bytea,attachment_no numeric,proc bytea)
 RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 DELETE FROM site WHERE (target,generation,volume,attachment,process_id)
   =(dest,g,vol,attachment_no,proc);
 RETURN FOUND;
END $$;
CREATE FUNCTION atomfast.arm_site(dest bytea,g numeric,vol bytea,attachment_no numeric,proc bytea)
 RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 IF g<>trunc(g) OR attachment_no<>trunc(attachment_no) OR EXISTS(
   SELECT FROM witness_job WHERE target<>dest OR generation>g
 ) THEN RAISE EXCEPTION 'incompatible site'; END IF;
 INSERT INTO site(target,generation,volume,attachment,process_id)
 VALUES(dest,g,vol,attachment_no,proc);
 -- No receipt or already recorded state is inherited by a new generation.
 INSERT INTO witness_job(target,generation,instance,stream,seq,revision,operation)
 SELECT dest,g,instance,stream,seq,revision,CASE WHEN revision=1 THEN 1 ELSE 2 END
 FROM raw_version ON CONFLICT DO NOTHING;
END $$;
REVOKE ALL ON ALL ROUTINES IN SCHEMA atomfast FROM PUBLIC;
COMMIT;
