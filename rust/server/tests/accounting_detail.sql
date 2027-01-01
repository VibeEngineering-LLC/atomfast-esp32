-- Isolated fixture. Measurement 1 and dependent event 3.
GRANT EXECUTE ON FUNCTION atomfast.restore_accounting(bytea,int,bytea,bytea,numeric,numeric,bytea,bytea[]) TO af_witness_probe;
INSERT INTO atomfast.accounting_stream
 SELECT decode(repeat('07',24),'hex'),i,decode(repeat('09',24),'hex'),s
 FROM (VALUES (1,1),(3,2)) AS x(i,s);
