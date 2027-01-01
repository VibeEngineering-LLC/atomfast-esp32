-- S1. Only the attester of a live grant may inspect a version.
-- Denial yields no row. A permitted lookup without evidence yields NULL.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE FUNCTION atomfast.eviction_evidence(token bytea,lane int,book bytea,
    dest bytea,g numeric,rev numeric,device bytea,position_no numeric,ver bigint)
RETURNS TABLE(body bytea) LANGUAGE sql SECURITY DEFINER
SET search_path=pg_catalog,atomfast,pg_temp AS $$
 SELECT e.body FROM admission a
 JOIN scope s USING(principal,worker)
 LEFT JOIN evidence e ON (e.target,e.generation,e.instance)=(a.target,a.generation,s.instance)
  AND e.stream=1 AND e.seq=position_no AND e.revision=ver
 WHERE a.permit=token AND a.worker=lane AND a.target=dest AND a.generation=g AND a.binding=rev
  AND s.instance=device AND position_no BETWEEN 1 AND 18446744073709551615
  AND trunc(position_no)=position_no AND ver BETWEEN 1 AND 4294967295
  AND can_attest(token,lane,book,dest,g)
$$;
REVOKE ALL ON FUNCTION atomfast.eviction_evidence(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,bigint) FROM PUBLIC;
COMMIT;
