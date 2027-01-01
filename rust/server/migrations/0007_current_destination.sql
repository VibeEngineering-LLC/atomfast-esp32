-- Read the existing primary destination for the authenticated instance.
-- No enrollment, permit disclosure, renewal or receipt update.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE FUNCTION atomfast.current_destination(p bytea) RETURNS bytea
LANGUAGE plpgsql VOLATILE STRICT SECURITY DEFINER
SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE candidate bytea;
BEGIN
 IF length(p)<>56 OR substring(p,1,8)<>decode('4146440100000000','hex')
    OR substring(p,9,24) IN (decode(repeat('00',24),'hex'),decode(repeat('ff',24),'hex'))
    OR substring(p,33,24)=decode(repeat('00',24),'hex') THEN RETURN NULL; END IF;
 SELECT a.target||pack(a.generation,8)||pack(a.binding,8) INTO candidate
 FROM admission a
 WHERE a.principal=session_user AND a.worker=0
 AND a.target<>decode(repeat('00',24),'hex') AND a.generation>0 AND a.binding>0;
 -- Reuse the same instance, site, process and expiration checks as a grant.
 IF candidate IS NULL OR atomfast.current_grant(
     decode('4146470100000000','hex')||candidate||substring(p,9,48)
 ) IS NULL THEN RETURN NULL; END IF;
 RETURN p||candidate;
END $$;
REVOKE ALL ON FUNCTION atomfast.current_destination(bytea) FROM PUBLIC;
COMMIT;
