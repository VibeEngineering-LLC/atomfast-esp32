-- Only in an isolated fixture after 0003 and accept_fixture.sql.
GRANT EXECUTE ON FUNCTION atomfast.check_manifest(bytea),
 atomfast.manifest_one(bytea,int,boolean) TO af_m1_probe;
