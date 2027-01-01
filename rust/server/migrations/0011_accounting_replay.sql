-- AFQ1 sections 249 and 259. Attester-only projection. No receipts.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
CREATE TABLE atomfast.accounting_latest(
 target id24 NOT NULL, generation u64 NOT NULL, area id24 NOT NULL,
 stream_index smallint NOT NULL, revision u64 NOT NULL CHECK(revision>0),
 journal id24 NOT NULL, event boolean NOT NULL,
 total u64 NOT NULL, unconfirmed u64 NOT NULL CHECK(unconfirmed<=total),
 without_detail u64 NOT NULL CHECK(without_detail<=total), body bytea NOT NULL,
 PRIMARY KEY(target,generation,area,stream_index),
 FOREIGN KEY(area,stream_index) REFERENCES accounting_stream(area,stream_index)
);
REVOKE ALL ON atomfast.accounting_latest FROM PUBLIC;

-- Row layout (little endian): slot, instance[24], stream u32, revision u64,
-- class, four u64 counters/mask, boot u16, two u64 bounds, 64-byte intervals.
CREATE FUNCTION atomfast.restore_accounting(token bytea,lane int,book bytea,dest bytea,
 g numeric,bound_rev numeric,zone bytea,items bytea[]) RETURNS int
 LANGUAGE plpgsql SECURITY DEFINER STRICT SET search_path=pg_catalog,atomfast,pg_temp AS $$
DECLARE b bytea; slot int:=0; rev numeric; last_slot int:=0; old accounting_latest;
BEGIN
 IF cardinality(items) NOT BETWEEN 1 AND 64 OR array_ndims(items)<>1
 OR NOT can_attest(token,lane,book,dest,g) THEN RETURN 0; END IF;
 -- Lock scope and catalogue in slot order before writing any row.
 FOREACH b IN ARRAY items LOOP
  IF b IS NULL OR length(b)<88 OR length(b)>88+64*16317 OR (length(b)-88)%64<>0 THEN RETURN 0; END IF;
  slot:=get_byte(b,0);
  IF slot<=last_slot OR get_byte(b,37)>1 OR le(b,29,8)=0 THEN RETURN 0; END IF;
  last_slot:=slot;
  PERFORM 1 FROM admission a JOIN scope s USING(principal,worker)
   JOIN attester t ON (t.permit,t.worker)=(a.permit,a.worker)
   JOIN site z ON (z.target,z.generation)=(a.target,a.generation)
   JOIN accounting_stream c ON c.inst=s.instance
   WHERE a.permit=token AND a.worker=lane AND a.target=dest AND a.generation=g
    AND a.binding=bound_rev AND c.area=zone AND c.stream_index=slot
    AND c.inst=substring(b from 2 for 24) AND c.stream=le(b,25,4)
   FOR SHARE OF a,s,c,t,z;
  IF NOT FOUND THEN RETURN 0; END IF;
 END LOOP;
 FOREACH b IN ARRAY items LOOP
  slot:=get_byte(b,0); rev:=le(b,29,8);
  INSERT INTO accounting_latest AS t VALUES(dest,g,zone,slot,rev,book,get_byte(b,37)=1,
    le(b,38,8),le(b,46,8),le(b,54,8),b)
  ON CONFLICT(target,generation,area,stream_index) DO UPDATE
   SET revision=excluded.revision,event=excluded.event,total=excluded.total,
    unconfirmed=excluded.unconfirmed,without_detail=excluded.without_detail,body=excluded.body
   WHERE t.revision<excluded.revision AND t.journal=excluded.journal AND t.event=excluded.event;
  IF NOT FOUND THEN
   SELECT * INTO STRICT old FROM accounting_latest
    WHERE target=dest AND generation=g AND area=zone AND stream_index=slot;
   IF old.journal<>book OR old.body<>b THEN RAISE EXCEPTION 'inconsistent accounting projection'; END IF;
  END IF;
 END LOOP;
 IF NOT can_attest(token,lane,book,dest,g) THEN RAISE EXCEPTION 'expired accounting grant'; END IF;
 RETURN cardinality(items);
END $$;
REVOKE ALL ON FUNCTION atomfast.restore_accounting(bytea,int,bytea,bytea,numeric,numeric,bytea,bytea[]) FROM PUBLIC;
COMMIT;
