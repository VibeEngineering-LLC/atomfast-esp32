-- Isolated fixture only. Synthetic event catalogue.
GRANT EXECUTE ON FUNCTION atomfast.restore_accounting(bytea,int,bytea,bytea,numeric,numeric,bytea,bytea[]) TO af_witness_probe;
INSERT INTO atomfast.accounting_stream
 SELECT decode(repeat('07',24),'hex'),i,decode(repeat('09',24),'hex'),7+i
 FROM generate_series(1,2) AS i;
