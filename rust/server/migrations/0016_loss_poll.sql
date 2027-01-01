-- The revision is an untrusted work hint. Only attest_loss can seal a snapshot.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE FUNCTION atomfast.poll_loss(token bytea,lane int,book bytea,dest bytea,g numeric,
 bound numeric,zone bytea,minimum numeric) RETURNS numeric
 LANGUAGE plpgsql SECURITY DEFINER STRICT SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE rev numeric; parts int; intervals int; declared numeric;
BEGIN
 IF NOT can_attest(token,lane,book,dest,g) OR minimum<1 OR minimum<>trunc(minimum)
    OR NOT EXISTS(SELECT FROM admission a JOIN scope s USING(principal,worker)
       WHERE a.permit=token AND a.worker=lane AND a.binding=bound
         AND a.target=dest AND a.generation=g)
 THEN RAISE EXCEPTION 'inactive loss monitor' USING ERRCODE='42501'; END IF;
 -- An authorized site can start before registration. Do not reveal
 -- whether an out-of-scope area belongs to another installation.
 IF NOT EXISTS(SELECT FROM admission a JOIN scope s USING(principal,worker)
       JOIN attempt_area x ON x.owner_instance=s.instance
       JOIN accounting_stream c ON c.inst=s.instance AND c.area=x.instance
       WHERE a.permit=token AND a.worker=lane AND a.binding=bound
         AND a.target=dest AND a.generation=g AND x.instance=zone)
 THEN RETURN 0; END IF;
 -- Do not fall back to an older snapshot while a newer one is arriving.
 SELECT p.revision INTO rev FROM loss_piece p
 WHERE (p.target,p.generation,p.binding,p.area)=(dest,g,bound,zone)
   AND p.revision>=minimum ORDER BY p.revision DESC LIMIT 1;
 IF NOT FOUND OR EXISTS(SELECT FROM loss_receipt r WHERE
   (r.permit,r.worker,r.journal,r.target,r.generation,r.binding,r.area,r.revision)
     =(token,lane,book,dest,g,bound,zone,rev)) THEN RETURN 0; END IF;
 SELECT count(*) FILTER(WHERE kind=15), count(*) FILTER(WHERE kind=16),
        max(le(wire,296,8)) FILTER(WHERE kind=15 AND idx=0)
 INTO parts,intervals,declared FROM loss_piece
 WHERE (target,generation,binding,area,revision)=(dest,g,bound,zone,rev);
 IF parts<>15 OR declared IS DISTINCT FROM intervals::numeric THEN RETURN 0; END IF;
 IF NOT can_attest(token,lane,book,dest,g) THEN RAISE EXCEPTION 'expired grant'; END IF;
 RETURN rev;
END $$;
REVOKE ALL ON FUNCTION atomfast.poll_loss(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric) FROM PUBLIC;
COMMIT;
