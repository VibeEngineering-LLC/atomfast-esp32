-- Isolated grant test only. Apply after 0007 and grant_fixture.sql.
GRANT EXECUTE ON FUNCTION atomfast.current_destination(bytea) TO af_m1_probe;
