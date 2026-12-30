# M1 · Первичные данные расчёта и пробы совместимости
База edbaed054bfef6aab7587e10222f9487cbbece2c. Проект 08.md до ссылки на приложение ca9e44f4d86f7a530219a63d7c7b16c37262284bc505ecfde2b238f0a6f0d7fe. 29.12.2026.

## Контрольный опыт §21
Штатный rustc поставки esp, исходник core из её sysroot/lib/rustlib/src/rust. Оба процесса завершились с кодом 0. Из вывода компоновщика исключён абсолютный путь к ld.exe. Заголовок получен xtensa-esp32s3-elf-readelf -h core.o. Полной связки с адаптером здесь нет.

~~~
rustc.exe A53C7D414714D6F4397B65EF7C9F682702F83AF0ECFF8D92FACC0D4429960768
xtensa-esp32s3-elf-gcc.exe 39E6590B83878697BD4A8D0FD4DC493D8D1950917F925224D3EBE81AFE6F974C
xtensa-esp32s3-elf-readelf.exe A8CDEDD3FC364F2A1D3181FF8C60E31556904AF583D5B5DB22E92D21818D91F9
esp-idf-v5.5.7-official.zip 78D691644A0033CCF36E4E4E5EFD59466AFE5A5A91AF6435939D72654B2D6709
rustc 1.100.0-nightly (860c29730 2026-11-16) (1.100.0.0)
binary: rustc
commit-hash: 860c29730837cf4d09ed05567438603730388d2a
commit-date: 2026-11-16
host: x86_64-pc-windows-msvc
release: 1.100.0-nightly
LLVM version: 23.1.2
14.4.0
rustc --crate-name core --edition=2024 --crate-type rlib --target xtensa-esp32s3-espidf library/core/src/lib.rs -o libcore.rlib
xtensa-esp32s3-elf-gcc -nostdlib -r -Wl,--whole-archive libcore.rlib -Wl,--no-whole-archive -o core.o
ELF Header:
  Magic:   7f 45 4c 46 01 01 01 00 00 00 00 00 00 00 00 00
  Class:                             ELF32
  Data:                              2's complement, little endian
  Version:                           1 (current)
  OS/ABI:                            UNIX - System V
  ABI Version:                       0
  Type:                              REL (Relocatable file)
  Machine:                           Tensilica Xtensa Processor
  Version:                           0x1
  Entry point address:               0x0
  Start of program headers:          0 (bytes into file)
  Start of section headers:          44856780 (bytes into file)
  Flags:                             0x0
  Size of this header:               52 (bytes)
  Size of program headers:           0 (bytes)
  Number of program headers:         0
  Size of section headers:           40 (bytes)
  Number of section headers:         12206
  Section header string table index: 12205
libcore.rlib ADAE9C6FFDD760FDF527F9B22F94759623B0884BCD88D440E941382542183F87
core.o 348344D9467300E6D8A869E262B6DF72924B60D81BACE021493BB404118414ED
ld.exe: warning: lib.rmeta-link: missing .note.GNU-stack section implies executable stack
ld.exe: NOTE: This behaviour is deprecated and will be removed in a future version of the linker
~~~

На 09 при полной компоновке проверить предупреждения о разрешениях и фактические права памяти целевой системы. Этот объект не загружать. Формат REL не определяет защиту стека готового образа.

## S1
SDK из проверенного официального ZIP выше, components/partition_table/gen_esp32part.py. Вход CSV ниже, PartitionTable.from_csv, verify, verify_size_fits, to_binary, from_binary, verify, to_csv. Сопоставление канонических строк до и после, повторная сериализация. Запись журнала в пропуске секторов 35…37 не добавляется в таблицу.

~~~
gen_esp32part.py e1fb124e02cfb2e22490a37f17ce3bf4c350e8dfc0f8194428abfff9e8acd0fa
nvs,data,nvs,0x9000,0x6000,
phy_init,data,phy,0xf000,0x1000,
otadata,data,ota,0x10000,0x2000,
nvs_keys,data,nvs_keys,0x12000,0x1000,
cfg_a,0x40,6,0x13000,0x7000,
cfg_b,0x40,7,0x1a000,0x7000,
sel,0x40,8,0x21000,0x2000,
spare,0x40,10,0x26000,0x2000,
em_a,0x40,11,0x28000,0xc000,
em_b,0x40,12,0x34000,0xc000,
ota_0,app,ota_0,0x40000,0x500000,
ota_1,app,ota_1,0x540000,0x500000,
meas,0x40,15,0xa40000,0x100000,
events,0x40,16,0xb40000,0x80000,
afm1,0x40,17,0xbc0000,0x1440000,
verify_size_fits(33554432) OK, 3072 bytes SHA256 371e13b0f47ebe5edea690bffc2beb6e9dc344f10c5ae4504fb1a041e377fb79
# ESP-IDF Partition Table
# Name, Type, SubType, Offset, Size, Flags
nvs,data,nvs,0x9000,24K,
phy_init,data,phy,0xf000,4K,
otadata,data,ota,0x10000,8K,
nvs_keys,data,nvs_keys,0x12000,4K,
cfg_a,64,6,0x13000,28K,
cfg_b,64,7,0x1a000,28K,
sel,64,8,0x21000,8K,
spare,64,10,0x26000,8K,
em_a,64,11,0x28000,48K,
em_b,64,12,0x34000,48K,
ota_0,app,ota_0,0x40000,5M,
ota_1,app,ota_1,0x540000,5M,
meas,64,15,0xa40000,1M,
events,64,16,0xb40000,512K,
afm1,64,17,0xbc0000,20736K,

15/15 normalized rows identical, binary roundtrip identical
~~~

## В12 · Дискретная расчётная модель
Счёт времени в мс, отсечка 0 после 60 с подготовки. Добавляем 1 мс для представления поступления строго после отсечки. Для произвольной доли такта действует та же верхняя оценка 71 + 9. Достаточно просмотреть окна при каждом добавлении, между поступлениями сумма не растёт. На повтор 44 после отсутствия при сверке выделено по 22 каждому. Сверка и повтор поправки занимают одно место в следующем такте с окончательным ответом. Публикации каждые 10 с с одним полным повтором, включая переход между проходами без простоя. После последней сверки при нехватке слотов выделена отдельная пара. В подготовке до нулевой отсечки шесть групп на отметках 0,10,…50 с от начала, каждая по двум собственным тактам в пределах 60 с. После завершения истории обычный режим. Расчёт не подтверждает скорость оборудования или сервера.

Для каждой версии отдельно храним факт записи, наличие независимого свидетельства и знание отправителя. В обычном успешном такте все три факта возникают по порядку до завершения такта. При обрыве первые 44 неизвестны отправителю, у последней позиции второго исполнителя свидетельство появляется после промежуточного ответа. Сверяем фактические пары с ожидаемыми по сценарию до повтора. В каждой нечётной группе подмена первого отсутствия на подтверждение должна вызвать несовпадение. Удаление последнего свидетельства при сохранённом знании отправителя блокирует завершение даже при правильном числе выдач. Переход ко второй версии проверять до сброса массивов. Для поправок версия 2. Отдельно моделировать запись, свидетельство и известное подтверждение с тактом. Из первых двух и последней поправок по очереди исключить устойчивую запись, свидетельство либо окончательный ответ, заменить версию и сдвинуть срок при неизменном плане. Во всех случаях завершение недопустимо. В положительном опыте каждая запись уже устойчива в такте выдачи, у последней в такте ответ промежуточный до сверки. Запуск без оптимизации Python, проверки assert обязательны.

~~~python
from collections import deque
from bisect import bisect_left
for phase in (0,3):
    H=10682742
    peaks={phase+20*k for k in range(1440)}
    A=[]; checks=[]; faults=0; moved=0
    def match(got,expected):
        assert got==expected
    def negative(got,expected):
        try: match(got,expected)
        except AssertionError: return
        raise ValueError('history mutation')
    # Independent state per historical key in this version.
    # Each pass starts with no evidence for its new version.
    def complete():
        return stored.count(1)==witness.count(1)==known.count(1)==H
    for run in range(2):
        if run: assert complete()
        stored,witness,known=(bytearray(H+1) for _ in range(3))
        cursor=1
        version=run+1
        # Immutable dense manifest: (key,version) for keys 1..H.
        def frame(key,n):
            return [(i,version) for i in range(key,key+n)]
        left=H
        for group in range(1,12141):
            pending=True
            for j in range(10):
                if not left: break
                t=len(A)
                loss=pending and t-1 not in peaks and t-2 not in peaks
                n=min(88,left); left-=n
                start=H-left-n+1
                sent=frame(start,n)
                count=min(88,H-cursor+1)
                ref=[(cursor+j,run+1) for j in range(count)]
                match(sent,ref)
                if j==0:
                    negative(sent[:-1]+sent[:1],ref)
                    negative([(start+H,version)]+sent[1:],ref)
                    negative([(start,3-version)]+sent[1:],ref)
                cursor+=count
                A.append([min(44,n),max(0,n-44),loss])
                end=start+n
                assert not any(stored[start:end])
                first=start+44 if loss and group%2 else start
                stored[first:end]=bytes([1])*(end-first)
                terminal=end-int(loss)
                witness[first:terminal]=stored[first:terminal]
                visible=start+44 if loss else start
                known[visible:terminal]=witness[visible:terminal]
                # Triples: durable write, witness, final application.
                ticks=[(t,t,t)]*n
                if loss:
                    assert n==88
                    ticks[:44]=[(-1,-1,-1) if group%2 else (t,t,-1)]*44
                    ticks[-1]=(t,-1,-1)
                    assert stored[end-1] and not witness[end-1] and not known[end-1]
                    witness[end-1]=1
                    ticks[-1]=(t,t,-1)
                    check_tick=len(A)
                    checks.append(check_tick); A.append([23,22,False])
                    verify=sent[:44]+sent[-1:]
                    match(verify,ref[:44]+ref[87:])
                    negative(verify[:-1]+sent[44:45],ref[:44]+ref[87:])
                    replies=[(stored[u],witness[u]) for u,v in verify]
                    expected=[(0,0) if group%2 else (1,1)]*44+[(1,1)]
                    match(replies,expected)
                    if group%2:
                        negative([(1,1)]+replies[1:],expected)
                    for (u,v),(present,proven) in zip(verify,replies):
                        assert v==version and not known[u]
                        known[u]=present and proven
                        if known[u]: ticks[u-start]=(*ticks[u-start][:2],check_tick)
                    if group%2:
                        rewrite=verify[:44]
                        match(rewrite,ref[:44])
                        negative(rewrite[:-1]+sent[44:45],ref[:44])
                        assert ticks[:44]==[(-1,-1,-1)]*44
                        write_tick=len(A)
                        A.append([22,22,False])
                        for u,v in rewrite:
                            assert v==version and not (stored[u] or witness[u] or known[u])
                            stored[u]=1
                            witness[u]=stored[u]
                            known[u]=witness[u]
                            ticks[u-start]=(write_tick,)*3
                    pending=False; faults+=1; moved+=int(j!=0)
                timing=[(t,t,t)]*count
                if loss:
                    timing[:44]=[(t+2,)*3 if group%2 else (t,t,t+1)]*44
                    timing[-1]=(t,t,t+1)
                    for pos in (0,43,87):
                        for col in range(3):
                            bad=ticks.copy()
                            item=list(bad[pos]); item[col]-=1
                            bad[pos]=tuple(item)
                            negative(bad,timing)
                match(ticks,timing)
            assert not pending
        assert cursor==H+1 and left==0 and len(A)==139605*(run+1)
        assert complete()
        witness[H]=0
        assert not complete()
        witness[H]=1
        assert complete()
    print(phase,len(A),faults,moved)
    # Milliseconds from end of preparation. First heartbeat at tick zero.
    lag=0; used=set()
    for p in range(0,len(A)*300,10000):
        k=bisect_left(checks,(p+299)//300)
        if k+1>=len(checks):
            checks.extend([len(A),len(A)+1])
            A.extend([[0,0,False],[0,0,False]])
        for i in (k,k+1):
            t=checks[i]
            assert t not in used and 300*t>=p
            used.add(t); A[t][1]+=11
        lag=max(lag,300*(t+1)-p)
    assert lag<=9000
    Q=deque(); count=peak=new=retry=served=0
    high=[0]*4
    confirmed=set(); issued=set(); checked=set(); last=None
    # Test ordinals 1..H historical, H+1 onward current.
    def ids(k):
        return range(H+71*k+61,H+71*k+72)
    batch=[u for k in range(910) for u in ids(k)][:10000]
    assert len(set(batch))==10000 and min(batch)>H
    manifest={H+71*k+j:(k,j>60) for k in range(1440) for j in range(1,72)}
    expected=[u for u,(k,measure) in manifest.items() if measure][:10000]
    ledger={}; attempts=[]; replies=[]
    changes={}; proofs={}; accepted={}
    def finish(u,t):
        assert u in changes and u not in proofs and u not in accepted
        proofs[u]=(2,t)
        accepted[u]=(2,t)
    def settled():
        return changes==writes and changes.keys()==proofs.keys()==accepted.keys()==set(expected) and all(
            proofs[u]==accepted[u]==(2,deadline[u]) for u in expected)
    def verify_chunk(t,rows,acks):
        k,part=divmod(t-phase,20)
        assert 0<=k<1440 and part in (1,2)
        start=H+71*k+(1 if part==1 else 37)
        assert rows==list(range(start,start+(36 if part==1 else 35)))
        assert acks==rows and all(u not in ledger for u in acks)
    def eligible(u,t):
        return u in ledger and manifest[u][1] and ledger[u]<=300*t and u in confirmed
    def reject(t,rows,acks):
        try: verify_chunk(t,rows,acks)
        except AssertionError: return
        raise ValueError('undetected mutation')
    for t,(a,b,loss) in enumerate(A):
        x=36 if t-1 in peaks else 35 if t-2 in peaks else 0
        served+=x
        assert not (x and loss)
        if x:
            k=(t-phase)//20
            group=list(range(H+1+71*k,H+72+71*k))
            rows=group[:36] if x==36 else group[36:]
            acks=rows.copy()
            if x==35:
                for wrong in (rows[-2],group[0],H,H+71*(k+1)+1):
                    changed=rows[:-1]+[wrong]
                    reject(t,changed,changed)
                    reject(t,rows,changed)
                assert not eligible(rows[-1],t)
            verify_chunk(t,rows,acks)
            for u in acks:
                born,measure=manifest[u]
                end=300*(t+1)
                assert 0<end-(300*(20*born+phase)+1)<=900
                ledger[u]=end
                if measure: confirmed.add(u)
        fresh=(1+int(t%4==1)) if 20001<=t<=28000 else 0
        again=int(20002<=t<=28001)
        if t==20000:
            assert batch==expected and set(batch)<=confirmed
            assert not eligible(H,t) and not eligible(H+1,t)
            assert not eligible(H+71*1440,t)
        if again:
            assert last in issued and last not in checked
            checked.add(last); replies.append((t,last))
            assert changes[last]==(2,t-1)
            finish(last,t)
        for u in batch[new:new+fresh]:
            assert eligible(u,t) and u not in issued and u>H
            issued.add(u); last=u; attempts.append((t,u))
            changes[u]=(2,t)
            if u!=batch[new+fresh-1]: finish(u,t)

        new+=fresh; retry+=again
        y=min(20,x); z=x-y+fresh+again
        assert max(a,b)<=44 and max(y,z)<=20 and not(loss and y)
        high=list(map(max,high,[a,b,y,z]))
        for ms,v in [(300*t,fresh+again),(300*t+1,71 if t in peaks else 0)]:
            if not v: continue
            while Q and Q[0][0]<=ms-1000: count-=Q.popleft()[1]
            Q.append((ms,v)); count+=v; peak=max(peak,count)
    assert ledger.keys()==manifest.keys()
    assert confirmed=={u for u in manifest if manifest[u][1]}
    assert [u for t,u in attempts]==expected
    ideal=[]; proof=[]
    for block in range(2000):
        t0=20001+4*block
        keys=expected[5*block:5*block+5]
        ideal.extend(zip((t0,t0,t0+1,t0+2,t0+3),keys))
        proof.extend(zip(range(t0+1,t0+5),keys[1:]))
    assert attempts==ideal and replies==proof
    writes={u:(2,t) for t,u in ideal}
    deadline={u:t for t,u in ideal}
    deadline.update({u:t for t,u in proof})
    assert settled() and max(deadline.values())==28001
    for u in (expected[0],expected[1],expected[-1]):
        for side in (changes,proofs,accepted):
            value=side.pop(u)
            assert not settled()
            side[u]=(1,value[1])
            assert not settled()
            side[u]=(2,value[1]+1)
            assert not settled()
            side[u]=value
    assert settled()
    wrong=ideal.copy()
    wrong[11]=(20010,wrong[11][1])
    assert next(x[0] for x,y in zip(ideal,wrong) if x!=y)==20009
    assert [t for t,u in replies]==list(range(20002,28002))
    assert issued==set(batch) and len(checked)==8000 and checked<=issued
    assert peak<=80 and (new,retry,served)==(10000,8000,102240)
    print(len(A),len(used)//2,lag,high,peak,new,retry,served)

~~~

Вывод Python. Первая строка каждой пары задаёт сдвиг, число рабочих тактов истории, число отказов, число сдвинутых отказов. Вторая даёт число тактов с завершением публикаций, число групп публикаций в фазе истории, предельную задержку группы в мс, максимумы двух исторических и двух текущих частей, максимум в секунду, новые поправки, сверки и исходные позиции.

~~~
0 279210 24280 251
279212 8377 7500 [44, 44, 20, 19] 80 10000 8000 102240
3 279210 24280 251
279212 8377 7100 [44, 44, 20, 18] 80 10000 8000 102240
~~~

Окончание с последней парой через 60 + 279212 × 0,3 = 83823,6 с. Фактические два такта входят в предусмотренные 18. Для консервативной оценки 5908 свободных тактов дополнительно не вычитать их второй раз. Последняя поправка подтверждается через 2400,6 с от отсечки 20000. Расчёт относится только к заданному контрольному входу.
