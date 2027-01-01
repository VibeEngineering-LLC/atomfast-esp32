-- Synthetic profile only. Roll back both manifests and catalogue entries.
BEGIN;
SET LOCAL search_path=pg_catalog,atomfast,pg_temp;
DO $$
DECLARE
 o manifest_object;
 legacy text;
 label text;
 candidate text;
 b bytea;
 i int:=0;
 code int;
BEGIN
 IF current_database() !~ '^af_accept_09_flow_[0-9]+$' THEN RAISE EXCEPTION 'wrong test fixture'; END IF;
 FOREACH label IN ARRAY ARRAY[
  '', '"accounting_area":"@","accounting_index":"1",',
  '"accounting_area":"@","accounting_index":"1",',
  '"accounting_area":"@",','"accounting_index":"1",',
  '"accounting_area":"@","accounting_index":1,',
  '"accounting_area":"@","accounting_index":"01",',
  '"accounting_area":"@","accounting_index":"2",',
  '"accounting_area":null,"accounting_index":"1",',
  '"accounting_area":"@","accounting_index":"1","accounting_index":"1",',
  '"accounting_area":"@","accounting_index":"1",',
  '"accounting_area":"@","accounting_index":"1",',
  '"accounting_area":"@","accounting_index":"1",'
 ] LOOP
  i:=i+1;
  o.inst:=decode(repeat(to_hex(i+32),24),'hex');
  legacy:=format('{"channels":["flags","dose_msv","rate_usvh","pulses_2s","cps","battery_pct","temp_c"],"config_revision":"1","detector":{"id":"020000000001","kind":"ble_mac"},"input_stream":null,"instance":"%s","kind":"raw","lineage":{"known":true,"predecessor":null,"rank":"1"},"location":null,"model":"AtomFast Plus2","origin_board":{"id":"020000000002","kind":"factory"},"source":"1","stream":"1","units":["1","mSv","uSv/h","count","count/s","%%","degC"]}',encode(o.inst,'hex'));
  candidate:='{'||replace(label,'@',CASE i WHEN 11 THEN repeat('00',24) WHEN 12 THEN repeat('ff',24)
     WHEN 13 THEN encode(o.inst,'hex') ELSE repeat('15',24) END)||substring(legacy,2);
  b:=convert_to(candidate,'UTF8');
  INSERT INTO manifest_object VALUES(o.inst,7,1,1,sha256(b),length(b),NULL,1) RETURNING * INTO o;
  code:=publish_manifest(o,b);
  IF code IS DISTINCT FROM (CASE WHEN i<=2 THEN 1 WHEN i=3 THEN 4 ELSE 7 END) THEN
   RAISE EXCEPTION 'source case % returned %',i,code;
  END IF;
 END LOOP;
 IF (SELECT count(*) FROM accounting_stream)<>1 OR (SELECT count(*) FROM manifest_object WHERE body IS NOT NULL)<>2 THEN
   RAISE EXCEPTION 'unexpected publication';
 END IF;
END $$;
ROLLBACK;
