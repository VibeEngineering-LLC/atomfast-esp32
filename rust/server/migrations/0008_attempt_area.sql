-- AFQ1, S1. One stable storage instance per area. Retain ownership
-- independently of grants, workers, target changes and session lifetimes.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
LOCK TABLE atomfast.scope, atomfast.raw_source, atomfast.clock_anchor,
           atomfast.registration, atomfast.manifest_object IN SHARE ROW EXCLUSIVE MODE;
CREATE TABLE atomfast.attempt_area (
  instance id24 PRIMARY KEY CHECK(instance NOT IN
    (decode(repeat('00',24),'hex'),decode(repeat('ff',24),'hex')))
);
REVOKE ALL ON atomfast.attempt_area FROM PUBLIC;
CREATE UNIQUE INDEX attempt_area_prefix ON atomfast.attempt_area
  ((substring(instance,1,16)));

-- Fail the entire migration on conflicting history. Duplicate full IDs
-- across workers or catalogues represent the very same installation.
INSERT INTO atomfast.attempt_area(instance)
 SELECT instance FROM atomfast.scope
 UNION SELECT instance FROM atomfast.raw_source
 UNION SELECT instance FROM atomfast.clock_anchor
 UNION SELECT instance FROM atomfast.registration
 UNION SELECT inst FROM atomfast.manifest_object;

CREATE FUNCTION atomfast.reserve_attempt_area() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,atomfast,pg_temp AS $$
BEGIN
 -- Only an exact match can be reused. The separate prefix index also
 -- arbitrates competing registrations in concurrent transactions.
 INSERT INTO atomfast.attempt_area(instance) VALUES(NEW.instance)
 ON CONFLICT (instance) DO NOTHING;
 RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION atomfast.reserve_attempt_area() FROM PUBLIC;
CREATE TRIGGER reserve_attempt_area AFTER INSERT OR UPDATE OF instance
 ON atomfast.scope FOR EACH ROW EXECUTE FUNCTION atomfast.reserve_attempt_area();
COMMIT;
