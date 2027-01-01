-- Isolated fixture only, after migration 0016.
GRANT EXECUTE ON FUNCTION atomfast.poll_loss(bytea,int,bytea,bytea,numeric,numeric,bytea,numeric) TO af_witness_probe;
