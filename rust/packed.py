from pathlib import Path
import gzip, json,hashlib
def pack():
    import sys
    base=Path(sys.argv[1])/'packed'
    base.mkdir(exist_ok=True)
    results={}
    for path in ['f1/index.html','f1/theme.js','f1/gateway.js','gateway.css','ui-theme.css','f1/stream.js','freshness.js']:
        src=Path('web')/path
        dest=base/(src.name+'.gz')
        raw=src.read_bytes()
        coded=gzip.compress(raw,compresslevel=9,mtime=0)
        assert len(coded)<len(raw) and gzip.decompress(coded)==raw
        if not dest.exists() or dest.read_bytes()!=coded:dest.write_bytes(coded)
        results[dest.name]=[len(raw),len(coded),hashlib.sha256(coded).hexdigest()]
    (base/'manifest.json').write_text(json.dumps(results,indent=2))
    print('STA',sum(x[0] for x in results.values()),sum(x[1] for x in results.values()))
    return results
if __name__=='__main__':pack()
