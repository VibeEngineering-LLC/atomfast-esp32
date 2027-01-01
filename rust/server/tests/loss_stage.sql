-- Run after event_manifest on an isolated, fresh database.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
DO $$
DECLARE summary bytea; detail bytea;
BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' THEN RAISE EXCEPTION 'wrong fixture'; END IF;
 IF (SELECT count(*) FROM loss_lock)<>1 OR (SELECT count(*) FROM loss_receipt)<>1
 OR (SELECT last_value FROM fixture_loss_cut)<>3
 OR NOT EXISTS(SELECT FROM loss_lock WHERE digest=(SELECT sha256(string_agg(wire,''::bytea ORDER BY kind,object_id,idx)) FROM loss_piece))
 OR has_function_privilege('af_m1_probe','atomfast.attest_loss(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,bytea,bytea,numeric,bytea)','EXECUTE')
 OR has_table_privilege('af_m1_probe','atomfast.loss_receipt','INSERT')
 THEN RAISE EXCEPTION 'unexpected lock, receipt or privileges'; END IF;
 IF (SELECT count(*) FROM loss_piece)<>17 OR EXISTS(SELECT FROM loss_piece WHERE
  area<>decode(repeat('15',24),'hex') OR revision<>3 OR target<>decode(repeat('01',24),'hex')
  OR generation<>5 OR binding<>6 OR get_byte(wire,45)<>1)
  OR EXISTS(SELECT FROM accounting_latest) OR EXISTS(SELECT FROM manifest_receipt WHERE kind>=15)
  OR has_table_privilege('af_m1_probe','atomfast.loss_piece','SELECT')
  OR has_table_privilege('af_m1_probe','atomfast.loss_piece','INSERT')
  OR has_function_privilege('af_m1_probe','atomfast.loss_page(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,int,numeric,int)','EXECUTE')
  OR has_function_privilege('af_m1_probe','atomfast.stage_loss(bytea,bytea,boolean)','EXECUTE')
 THEN RAISE EXCEPTION 'staging or permissions'; END IF;
 SELECT string_agg(substring(wire,105,least(200,2944-idx*200)),''::bytea ORDER BY idx)
 INTO summary FROM loss_piece WHERE kind=15;
 SELECT substring(wire,105,64) INTO STRICT detail FROM loss_piece WHERE kind=16;
 IF length(summary) IS DISTINCT FROM 2944 OR substring(summary,201,32) IS DISTINCT FROM sha256(detail)
 OR EXISTS(SELECT FROM loss_piece WHERE kind=15 AND substring(wire,73,32)<>sha256(summary))
 OR NOT EXISTS(SELECT FROM loss_piece WHERE kind=17 AND substring(wire,105,72)=decode(repeat('00',72),'hex'))
 THEN RAISE EXCEPTION 'digest or identity changed'; END IF;
END $$;
-- Request one witnessed summary fragment through the sender's actual grant.
SELECT set_config('fixture.packet',encode(a.target||a.session_id||a.permit||decode(repeat('04',24),'hex')
 ||pack(a.generation,8)||pack(a.binding,8)||pack(17,8)||decode('02000101b0010000','hex')
 ||set_byte(p.wire,45,3),'hex'),true) IS NOT NULL
 FROM admission a CROSS JOIN loss_piece p WHERE a.worker=1 AND p.kind=15 AND p.idx=0;
SET SESSION AUTHORIZATION af_m1_probe;
DO $$ BEGIN
 IF atomfast.manifest_one(decode(current_setting('fixture.packet'),'hex'),0,true) IS DISTINCT FROM 2
 THEN RAISE EXCEPTION 'missing live receipt'; END IF;
END $$;
RESET SESSION AUTHORIZATION;
UPDATE attester SET expires=clock_timestamp()-interval '1 second' WHERE worker=1;
SET SESSION AUTHORIZATION af_m1_probe;
DO $$ BEGIN
 IF atomfast.manifest_one(decode(current_setting('fixture.packet'),'hex'),0,true) IS DISTINCT FROM 3
 THEN RAISE EXCEPTION 'expired receipt accepted'; END IF;
END $$;
RESET SESSION AUTHORIZATION;
ROLLBACK;
