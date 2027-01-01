-- Read only the current sender's externally provisioned authorization.
-- The caller supplies the complete binding and a fresh challenge. This
-- lookup cannot create a site, enroll a sender or renew an expired grant.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE FUNCTION atomfast.current_grant(p bytea) RETURNS bytea
LANGUAGE plpgsql VOLATILE STRICT SECURITY DEFINER
SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE a admission; left_us numeric;
BEGIN
 IF length(p)<>96 THEN RETURN NULL; END IF;
 IF substring(p,1,4)<>decode('41464701','hex') OR get_byte(p,4)>1
    OR substring(p,6,3)<>decode('000000','hex')
    OR substring(p,73,24)=decode(repeat('00',24),'hex') THEN RETURN NULL; END IF;
 SELECT x.* INTO a FROM admission x
 JOIN site z USING(target,generation)
 JOIN scope s USING(principal,worker)
 WHERE x.principal=session_user AND x.worker=get_byte(p,4)
 AND z.started=pg_postmaster_start_time()
 AND x.target=substring(p,9,24) AND x.generation=le(p,32,8)
 AND x.binding=le(p,40,8) AND s.instance=substring(p,49,24)
 AND isfinite(x.expires);
 IF NOT FOUND THEN RETURN NULL; END IF;
 left_us:=floor(extract(epoch FROM (a.expires-clock_timestamp()))*1000000);
 IF left_us<=0 OR left_us>18446744073709551615 THEN RETURN NULL; END IF;
 RETURN p||a.session_id||a.permit||pack(left_us,8);
END $$;
REVOKE ALL ON FUNCTION atomfast.current_grant(bytea) FROM PUBLIC;
COMMIT;
