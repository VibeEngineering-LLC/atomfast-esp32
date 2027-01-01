"""Re-link an isolated, non-deployable S3 size check. No flash command."""
import csv
import json
from pathlib import Path
import subprocess
import sys

here = Path(__file__).resolve().parent
if sys.argv[4:] not in ([], ["--f1"]):
    sys.exit("Unexpected profile")
f1 = bool(sys.argv[4:])
build, archive, out = (Path(p).resolve() for p in sys.argv[1:4])
out.mkdir(exist_ok=False)
commands = json.loads((build/'compile_commands.json').read_text())
unit, = [v for v in commands if Path(v['file']).name=='bootloader_utility.c']
src = Path(unit['file']).read_text()
def span(text, a, b, replacement):
    assert text.count(a)==1 and text.count(b)==1
    start=text.index(a)
    return text[:start]+replacement+text[text.index(b,start):]

src=span(src,'int bootloader_utility_get_selected_boot_partition(', '/* Return true if a partition has a valid app image', (here/'bridge.inc').read_text()+"""
int bootloader_utility_get_selected_boot_partition(const bootloader_state_t *bs){
    if(correct_table(bs)){
        int slot=m1_decide();
        if(slot>=0 && slot<=1 && slot==permitted) return slot;
    }
    m1_service();
}

""")
needle='if (bootloader_load_image(partition, data) == ESP_OK)'
assert src.count(needle)==1
src=src.replace(needle,'if (authorized(partition) && bootloader_load_image(partition, data) == ESP_OK)')
src=span(src,'void bootloader_utility_load_boot_image(', 'static void load_image(const esp_image_metadata_t *image_data)\n{', """
void bootloader_utility_load_boot_image(const bootloader_state_t *bs,int index){
    esp_image_metadata_t image={0};
    if(index<0 || index>1 || index!=permitted) m1_service();
    if(try_load_partition(&bs->ota[index],&image)) load_image(&image);
#if !AF_F1_READ_ONLY
    if(!trial_operation) m1_service();
    uint64_t op=trial_operation;
    trial_operation=0;
    permitted=-1;
    int w=m1_recover(index,expected_hash,op);
    if(w<0 || w>1 || w==index || permitted!=w || trial_operation) m1_service();
    memset(&image,0,sizeof(image));
    if(try_load_partition(&bs->ota[w],&image)) load_image(&image);
#endif
    m1_service();
}
""")
(out/'utility.c').write_text(src)
types={'app':0,'data':1,'0x40':64}
subs={'nvs':2,'phy':1,'ota':0,'nvs_keys':4,'ota_0':16,'ota_1':17}
with (out/'s1.inc').open('w') as h:
    for label,typ,sub,off,length,flags in csv.reader((here.parent/'gateway/partitions.csv').read_text().splitlines()):
        assert not flags and label.isidentifier() and int(off,0)+int(length,0)<=0x2000000
        sub=int(sub) if sub.isdecimal() else subs[sub]
        print('{0x50aa,%d,%d,{%s,%s},"%s",0},'%(types[typ],sub,off,length,label),file=h)

gcc, options=unit['command'].split(' ',1)
def run(args):
    subprocess.run(args,cwd=build,check=True)
cmd=[v.replace('"','') if v.startswith('@') else v.replace(chr(92)+'"','"')
     for v in options.split(' -o ')[0].split()]
obj=out/'m1.o'
run([gcc,*cmd,f'-DAF_F1_READ_ONLY={int(f1)}','-Wno-unused-function','-Wno-unused-variable','-o',obj,'-c',out/'utility.c'])
ninja=(build/'build.ninja').read_text().split('\nbuild bootloader.elf: ',1)[1].split('\n\n',1)[0]
cfg=dict(line.strip().split(' = ',1) for line in ninja.splitlines()[1:] if ' = ' in line)
def flags(k):
    return cfg[k].replace('"','').split()
link=[v if not v.startswith('-Wl,--Map=') else '-Wl,--Map='+str((out/'m1.map').as_posix()) for v in flags('LINK_FLAGS')]
assert sum(v.startswith('-Wl,--Map=') for v in link)==1
# Reject a malformed partition table without rebooting in a loop.
# Keep the SDK reset on hardware initialization failure, before RWDT setup.
startup, = [v for v in commands if Path(v['file']).name=='bootloader_start.c']
entry=Path(startup['file']).read_text()
guard='if (boot_index == INVALID_INDEX) {'
stop=entry.index('bootloader_reset();',entry.index(guard))
entry=entry[:stop]+'m1_service();'+entry[stop+len('bootloader_reset();'):]
(out/'entry.c').write_text('extern void m1_service(void) __attribute__((noreturn));'+chr(10)+entry)
cc, init_options=startup['command'].split(' ',1)
assert cc==gcc
init_args=[v.replace('"','') if v.startswith('@') else v.replace(chr(92)+'"','"')
           for v in init_options.split(' -o ')[0].split()]
run([gcc,*init_args,'-I'+str(Path(startup['file']).parent),'-o',out/'entry.o','-c',out/'entry.c'])
# The SDK locates bootloader_utility by archive name. Our replacement
# object must live in the same protected loader region during image load.
layout=Path(unit['file']).parents[2]/'bootloader/subproject/main/ld/esp32s3/bootloader.ld'
ld=layout.read_text()
needle='    *libbootloader_support.a:bootloader_utility.*(.literal .text .literal.* .text.*)'
assert ld.count(needle)==1
(out/'m1.ld').write_text(ld.replace(needle,'    *m1.o(.literal .text .literal.* .text.*)'+chr(10)+'    *libatomfast_boot.a:*(.literal .text .literal.* .text.*)'+chr(10)+needle))
link[link.index('bootloader.ld')]=(out/'m1.ld').as_posix()
run([gcc,*flags('FLAGS'),*link,'CMakeFiles/bootloader.elf.dir/project_elf_src_esp32s3.c.obj',obj,out/'entry.o',archive,'-o',out/'m1.elf',*flags('LINK_PATH'),*flags('LINK_LIBRARIES')])
