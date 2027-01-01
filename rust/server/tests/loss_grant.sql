-- Isolated fixture only, after 0013.
GRANT EXECUTE ON FUNCTION atomfast.loss_page(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,int,numeric,int) TO af_witness_probe;
GRANT EXECUTE ON FUNCTION atomfast.attest_loss(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric,bytea,bytea,numeric,bytea) TO af_witness_probe;

-- Cut the first receipt between independent append and database confirmation.
CREATE SEQUENCE atomfast.fixture_loss_cut;
CREATE FUNCTION atomfast.skip_first_loss() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF nextval('atomfast.fixture_loss_cut')=1 THEN RETURN NULL; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER fixture_loss_cut BEFORE INSERT ON atomfast.loss_receipt
 FOR EACH ROW EXECUTE FUNCTION atomfast.skip_first_loss();
