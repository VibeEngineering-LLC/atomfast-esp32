-- Run after monitored_loss_pass. The newly staged revision lacks
-- the last summary part. Neither it nor the older revision is selectable.
BEGIN;
DO $$ BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' OR
    (SELECT count(*) FROM atomfast.loss_piece)<>104 THEN RAISE EXCEPTION 'wrong fixture'; END IF;
END $$;
INSERT INTO atomfast.loss_piece
 SELECT target,generation,binding,area,revision+1,kind,object_id,idx,wire FROM atomfast.loss_piece
 WHERE kind<>15 OR idx<>14;
SET LOCAL SESSION AUTHORIZATION af_witness_probe;
DO $$ BEGIN
 -- Lane 1 has no receipt for the older revision.
 IF atomfast.poll_loss(decode(repeat('03',24),'hex'),1,decode(repeat('08',24),'hex'),
    decode(repeat('01',24),'hex'),5,6,decode(repeat('15',24),'hex'),1) IS DISTINCT FROM 0
 THEN RAISE EXCEPTION 'incomplete or stale revision selected'; END IF;
END $$;
ROLLBACK;
