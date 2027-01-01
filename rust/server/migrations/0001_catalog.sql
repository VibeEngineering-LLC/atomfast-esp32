-- M1 PostgreSQL 17. Run as a dedicated non-login schema owner in an empty
-- database. The access controller provisions grants, never the caller.
BEGIN;
CREATE SCHEMA atomfast;
REVOKE ALL ON SCHEMA atomfast FROM PUBLIC;
SET LOCAL search_path = pg_catalog, atomfast, pg_temp;
CREATE DOMAIN atomfast.u64 AS numeric(20,0)
  CHECK (VALUE BETWEEN 0 AND 18446744073709551615);
CREATE DOMAIN atomfast.id24 AS bytea CHECK (octet_length(VALUE)=24);

-- Local interlock only. The external supervisor owns the storage lease
-- and checks the observed volume, attachment and process before arming.
CREATE TABLE atomfast.site (
  singleton boolean PRIMARY KEY DEFAULT true CHECK(singleton),
  target id24 NOT NULL, generation u64 NOT NULL, volume id24 NOT NULL,
  attachment u64 NOT NULL CHECK(attachment>0), process_id id24 NOT NULL,
  started timestamptz NOT NULL DEFAULT pg_postmaster_start_time(),
  UNIQUE(target,generation)
);
-- One externally admitted binding per worker. No default target, public
-- enrollment, or permanent permission when the controller is unavailable.
CREATE TABLE atomfast.admission (
  principal name NOT NULL, worker smallint NOT NULL CHECK(worker IN (0,1)),
  target id24 NOT NULL, generation u64 NOT NULL, binding u64 NOT NULL,
  session_id id24 NOT NULL, permit id24 NOT NULL, expires timestamptz NOT NULL,
  PRIMARY KEY(principal,worker), UNIQUE(permit,worker),
  FOREIGN KEY(target,generation) REFERENCES site(target,generation) ON DELETE CASCADE
);
CREATE TABLE atomfast.scope (
  principal name NOT NULL, worker smallint NOT NULL, instance id24 NOT NULL,
  PRIMARY KEY(principal, worker, instance),
  FOREIGN KEY(principal,worker) REFERENCES admission ON DELETE CASCADE
);
-- Only published immutable dependencies belong here.
CREATE TABLE atomfast.raw_source (
  instance id24 NOT NULL, stream bigint NOT NULL CHECK(stream BETWEEN 1 AND 4294967295),
  source_revision u64 NOT NULL CHECK(source_revision>0), source_id u64 NOT NULL,
  config_revision u64 NOT NULL, dictionary_revision u64 NOT NULL CHECK(dictionary_revision>0),
  PRIMARY KEY(instance,stream,dictionary_revision)
);
CREATE TABLE atomfast.clock_anchor (
  instance id24 NOT NULL, dictionary_revision u64 NOT NULL, boot u64 NOT NULL,
  clock_id u64 NOT NULL, clock_revision u64 NOT NULL, mono_us u64 NOT NULL,
  utc_us bigint NOT NULL, valid_from u64 NOT NULL, valid_to u64 NOT NULL,
  CHECK(valid_from<=mono_us AND mono_us<valid_to),
  PRIMARY KEY(instance,dictionary_revision,boot)
);
CREATE TABLE atomfast.registration (
  instance id24 NOT NULL, stream bigint NOT NULL, seq u64 NOT NULL CHECK(seq>0),
  latest bigint NOT NULL, PRIMARY KEY(instance,stream,seq)
);
CREATE TABLE atomfast.raw_version (
  instance id24 NOT NULL, stream bigint NOT NULL, seq u64 NOT NULL,
  revision bigint NOT NULL CHECK(revision BETWEEN 1 AND 4294967295),
  previous bigint NOT NULL CHECK(previous=revision-1),
  dictionary_revision u64 NOT NULL, source_revision u64 NOT NULL,
  registration_order u64 NOT NULL, boot u64 NOT NULL, mono_us u64 NOT NULL,
  utc_us bigint, quality smallint NOT NULL CHECK(quality BETWEEN 0 AND 4),
  CHECK((utc_us IS NULL)=(quality=0)),
  clock_id u64, clock_revision u64,
  CHECK(revision=1 OR (clock_id IS NOT NULL AND clock_revision IS NOT NULL)),
  slot bytea NOT NULL CHECK(octet_length(slot)=128),
  PRIMARY KEY(instance,stream,seq,revision),
  FOREIGN KEY(instance,stream,seq) REFERENCES registration,
  FOREIGN KEY(instance,stream,dictionary_revision) REFERENCES raw_source
);
ALTER TABLE atomfast.registration ADD FOREIGN KEY(instance,stream,seq,latest)
  REFERENCES raw_version DEFERRABLE INITIALLY DEFERRED;
CREATE TABLE atomfast.witness_job (
  target id24 NOT NULL, generation u64 NOT NULL,
  instance id24 NOT NULL, stream bigint NOT NULL, seq u64 NOT NULL, revision bigint NOT NULL,
  operation smallint NOT NULL CHECK(operation IN (1,2)),
  state text NOT NULL DEFAULT 'pending', next_try timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY(target,generation,instance,stream,seq,revision),
  FOREIGN KEY(instance,stream,seq,revision) REFERENCES raw_version
);
CREATE TABLE atomfast.conflict (
  instance id24 NOT NULL, stream bigint NOT NULL, seq u64 NOT NULL, existing bigint NOT NULL,
  proposed bytea NOT NULL CHECK(octet_length(proposed)=176),
  resolution text, PRIMARY KEY(instance,stream,seq,existing,proposed),
  FOREIGN KEY(instance,stream,seq,existing) REFERENCES raw_version
);
CREATE VIEW atomfast.current_raw AS
 SELECT v.*,substring(slot,65,13) AS notification
 FROM registration r JOIN raw_version v USING(instance,stream,seq)
 WHERE r.latest=v.revision;
CREATE VIEW atomfast.undated AS SELECT * FROM current_raw WHERE utc_us IS NULL;
CREATE VIEW atomfast.dated AS SELECT * FROM current_raw WHERE utc_us IS NOT NULL;
COMMIT;
