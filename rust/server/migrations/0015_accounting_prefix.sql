-- S1. Legacy installations and AFQ1 areas share the attempt namespace.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
LOCK TABLE scope, accounting_stream, attempt_area IN SHARE ROW EXCLUSIVE MODE;
-- NULL identifies an installation. Area ownership survives stream deletion.
ALTER TABLE attempt_area ADD COLUMN owner_instance id24;
INSERT INTO attempt_area(instance)
 SELECT DISTINCT inst FROM accounting_stream ON CONFLICT (instance) DO NOTHING;
-- Abort on ambiguous history, including the same area with two owners.
INSERT INTO attempt_area(instance,owner_instance)
 SELECT DISTINCT area,inst FROM accounting_stream;

CREATE FUNCTION atomfast.claim_attempt_prefix(key_id id24, owner_id id24) RETURNS void
LANGUAGE plpgsql SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 INSERT INTO attempt_area(instance,owner_instance) VALUES(key_id,owner_id)
 ON CONFLICT (instance) DO NOTHING;
 IF NOT EXISTS (SELECT FROM attempt_area WHERE instance=key_id
                  AND owner_instance IS NOT DISTINCT FROM owner_id) THEN
   RAISE EXCEPTION 'attempt prefix already reserved' USING ERRCODE='23505';
 END IF;
END $$;
REVOKE ALL ON FUNCTION atomfast.claim_attempt_prefix(id24,id24) FROM PUBLIC;

CREATE OR REPLACE FUNCTION atomfast.reserve_attempt_area() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 PERFORM claim_attempt_prefix(NEW.instance,NULL);
 RETURN NEW;
END $$;

CREATE FUNCTION atomfast.reserve_accounting_area() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 PERFORM claim_attempt_prefix(NEW.inst,NULL);
 PERFORM claim_attempt_prefix(NEW.area,NEW.inst);
 RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION atomfast.reserve_accounting_area() FROM PUBLIC;
CREATE TRIGGER reserve_accounting_area AFTER INSERT OR UPDATE OF area,inst
 ON atomfast.accounting_stream FOR EACH ROW EXECUTE FUNCTION atomfast.reserve_accounting_area();
COMMIT;
