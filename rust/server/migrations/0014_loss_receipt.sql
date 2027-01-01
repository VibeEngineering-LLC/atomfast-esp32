-- S1. Only a trusted reader may freeze a verified AFQ1 bundle.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE TABLE atomfast.loss_lock(
 target id24,generation u64,binding u64,area id24,revision u64,
 digest bytea NOT NULL CHECK(length(digest)=32),
 PRIMARY KEY(target,generation,binding,area,revision)
);
CREATE TABLE atomfast.loss_receipt(
 permit id24,worker smallint,journal id24 NOT NULL,target id24,generation u64,
 binding u64,area id24,revision u64,ordinal u64 NOT NULL CHECK(ordinal>0),
 head bytea NOT NULL CHECK(length(head)=32),
 PRIMARY KEY(permit,worker,target,generation,binding,area,revision),
 UNIQUE(permit,worker,journal,ordinal),
 FOREIGN KEY(permit,worker) REFERENCES attester ON DELETE CASCADE,
 FOREIGN KEY(target,generation,binding,area,revision) REFERENCES loss_lock
);
REVOKE ALL ON atomfast.loss_lock,atomfast.loss_receipt FROM PUBLIC;

-- Zero ordinal prepares an immutable bundle without acknowledging it.
CREATE FUNCTION atomfast.attest_loss(token bytea,lane int,book bytea,dest bytea,g numeric,
 bound numeric,zone bytea,rev numeric,h bytea,catalogue bytea,num numeric,pin bytea)
 RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER STRICT
 SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE actual bytea; header bytea; ref bytea; prior numeric:=0; slot numeric; largest numeric:=0;
BEGIN
 IF NOT can_attest(token,lane,book,dest,g) OR num<0 OR num<>trunc(num)
 OR length(pin)<>(CASE WHEN num=0 THEN 0 ELSE 32 END) OR length(h)<>32
 OR length(catalogue) NOT BETWEEN 36 AND 2304 OR length(catalogue)%36<>0 THEN RETURN false; END IF;
 PERFORM pg_advisory_xact_lock(hashtextextended(encode(zone,'hex')||':'||rev::text,0));
 PERFORM 1 FROM admission a JOIN attester t USING(permit,worker)
 JOIN site z ON (z.target,z.generation)=(a.target,a.generation)
 WHERE a.permit=token AND a.worker=lane AND a.binding=bound AND t.journal=book
 AND t.principal=session_user AND a.target=dest AND a.generation=g FOR SHARE;
 IF NOT FOUND THEN RETURN false; END IF;
 SELECT sha256(string_agg(wire,''::bytea ORDER BY kind,object_id,idx)) INTO actual FROM loss_piece
 WHERE (target,generation,binding,area,revision)=(dest,g,bound,zone,rev);
 IF actual IS DISTINCT FROM h THEN RETURN false; END IF;
 SELECT substring(wire,105,200) INTO header FROM loss_piece
 WHERE (target,generation,binding,area,revision,kind,idx)=(dest,g,bound,zone,rev,15,0);
 IF NOT FOUND OR substring(header,161,32)<>sha256(catalogue)
 OR le(header,132,4)<>length(catalogue)/36 THEN RETURN false; END IF;
 FOR i IN 0..length(catalogue)/36-1 LOOP
   ref:=substring(catalogue,1+i*36,36); slot:=le(ref,0,8);
   IF slot<=prior THEN RETURN false; END IF;
   prior:=slot;
   SELECT greatest(largest,r.ordinal) INTO largest
   FROM active_manifest v JOIN manifest_receipt r USING(permit,worker,journal,target,generation,instance,kind,rev,object_id)
   JOIN accounting_stream c ON c.inst=v.instance AND c.stream=v.object_id
   JOIN source_origin x ON x.inst=c.inst AND x.area=c.area
   JOIN scope s ON (s.principal,s.worker,s.instance)=(v.sender,v.worker,c.inst)
   WHERE c.area=zone AND c.stream_index=slot AND c.inst=substring(ref,9,24) AND c.stream=le(ref,32,4)
     AND v.signer=session_user AND v.permit=token AND v.worker=lane AND v.journal=book
     AND v.target=dest AND v.generation=g AND v.kind=7 AND v.rev=1
     AND v.deadline>clock_timestamp() AND v.body=r.evidence FOR SHARE OF c,x,s,r;
   IF NOT FOUND THEN RETURN false; END IF;
 END LOOP;
 IF NOT can_attest(token,lane,book,dest,g) THEN RETURN false; END IF;
 IF num=0 THEN
   INSERT INTO loss_lock VALUES(dest,g,bound,zone,rev,h) ON CONFLICT DO NOTHING;
 END IF;
 IF NOT EXISTS(SELECT FROM loss_lock WHERE (target,generation,binding,area,revision,digest)
   =(dest,g,bound,zone,rev,h)) THEN RETURN false; END IF;
 IF num=0 THEN RETURN true; END IF;
 IF num<=largest OR EXISTS(SELECT FROM receipt WHERE (permit,worker,journal,ordinal)=(token,lane,book,num))
 OR EXISTS(SELECT FROM manifest_receipt WHERE (permit,worker,journal,ordinal)=(token,lane,book,num))
 THEN RETURN false; END IF;
 INSERT INTO loss_receipt VALUES(token,lane,book,dest,g,bound,zone,rev,num,pin) ON CONFLICT DO NOTHING;
 RETURN EXISTS(SELECT FROM loss_receipt WHERE (permit,worker,journal,target,generation,binding,area,revision,ordinal)
  =(token,lane,book,dest,g,bound,zone,rev,num));
END $$;
REVOKE ALL ON FUNCTION atomfast.attest_loss(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,bytea,bytea,numeric,bytea) FROM PUBLIC;

ALTER FUNCTION atomfast.stage_loss(bytea,bytea,boolean) RENAME TO stage_unsealed;
CREATE FUNCTION atomfast.stage_loss(p bytea,b bytea,inspect_only boolean) RETURNS int
 LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE dest bytea:=substring(p,1,24); g numeric:=le(p,96,8); bound numeric:=le(p,104,8);
 zone bytea:=substring(b,1,24); revno numeric:=le(b,56,8); result int;
BEGIN
 PERFORM pg_advisory_xact_lock(hashtextextended(encode(zone,'hex')||':'||revno::text,0));
 IF NOT EXISTS(SELECT FROM loss_lock WHERE (target,generation,binding,area,revision)=(dest,g,bound,zone,revno))
 THEN RETURN stage_unsealed(p,b,inspect_only); END IF;
 result:=stage_unsealed(p,b,true);
 IF result=8 AND get_byte(b,45)=1 THEN RETURN 4; END IF;
 IF result NOT IN (1,3) THEN RETURN result; END IF;
 IF EXISTS(SELECT FROM loss_receipt r JOIN attester t USING(permit,worker,journal)
   JOIN admission a USING(permit,worker)
   WHERE r.permit=substring(p,49,24) AND r.worker=get_byte(p,122)
     AND (r.target,r.generation,r.binding,r.area,r.revision)=(dest,g,bound,zone,revno)
     AND a.principal=session_user AND t.principal<>session_user
     AND least(t.expires,a.expires)>clock_timestamp())
 THEN RETURN CASE WHEN inspect_only THEN 2 ELSE 1 END; END IF;
 RETURN result;
END $$;
REVOKE ALL ON FUNCTION atomfast.stage_loss(bytea,bytea,boolean) FROM PUBLIC;
COMMIT;
