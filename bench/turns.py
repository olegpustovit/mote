"""turns.py TURNS NAME...: notes builds take turns in random order; medians and the first one as base. How 0.3.2 was compared; paths are those of that day."""
import subprocess, sys, time, os, re, statistics as S
home=os.path.expanduser('~/.cache/mote-work/'); L=home+'base31/target/release/load'; turns=int(sys.argv[1]); names=sys.argv[2:]
LOG=len(os.environ.get('LOGPIPE',''))>0
got={}
def note(n,k,v): got.setdefault(k,{}).setdefault(n,[]).append(v)
def dirty(p): return int(re.search(r'Private_Dirty:\s+(\d+)',open(f'/proc/{p}/smaps_rollup').read())[1])
def cpu(p): f=open(f'/proc/{p}/stat').read().rsplit(')',1)[1].split(); return (int(f[11])+int(f[12]))/os.sysconf('SC_CLK_TCK')
def load(port,path,c,s):
    o=subprocess.run(['taskset','-c','4-15',L,f'127.0.0.1:{port}',path,str(c),str(s)],capture_output=True,text=True,check=True).stdout
    m=re.search(r'rps=(\d+) p50=(\d+)us p99=(\d+)us.*errors=(\d+)',o); assert m and m[4]=='0',o; return [int(x) for x in m.groups()[:3]]
def drive(n,p,port,tag,path,c,s):
    a=cpu(p.pid); r=load(port,path,c,s); b=cpu(p.pid)
    note(n,tag+' rps',r[0]); note(n,tag+' p50 us',r[1]); note(n,tag+' p99 us',r[2]); note(n,tag+' cpu us/req',round((b-a)/(r[0]*s)*1e6,3))
def start(cmd,env,port,pipe=False):
    out=open(home+f'ab/log{port}','w')
    if pipe: r=subprocess.Popen(['taskset','-c','16-23','cat'],stdin=subprocess.PIPE,stdout=subprocess.DEVNULL); out=r.stdin
    p=subprocess.Popen(['taskset','-c','0,1',*cmd],env={**os.environ,**env},stdout=out,stderr=out)
    if pipe: r.stdin.close()
    for _ in range(300):
        try: import socket; socket.create_connection(('127.0.0.1',port),1).close(); return p
        except OSError: time.sleep(.01)
    raise SystemExit(open(home+'ab/log').read())
import random
NENV=lambda port:{'APP_DATABASE_URL':'postgres://postgres:lab@127.0.0.1:55432/mote_v03','APP_LISTEN':f'127.0.0.1:{port}','APP_DB_MAX':'8'}
def perf(n,p,port,tag,path,c,s):
    q=subprocess.Popen(['perf','stat','-x,','-e','instructions:u,instructions:k','-p',str(p.pid)],stderr=subprocess.PIPE,text=True); time.sleep(.15)
    a=cpu(p.pid); r=load(port,path,c,s); b=cpu(p.pid); q.send_signal(2); e=q.communicate()[1]; k=[int(l.split(',')[0]) if l.split(',')[0].isdigit() else 0 for l in e.splitlines() if 'instructions' in l]
    note(n,tag+' rps',r[0]); note(n,tag+' p50 us',r[1]); note(n,tag+' p99 us',r[2]); note(n,tag+' cpu us/req',round((b-a)/(r[0]*s)*1e6,3)); [note(n,tag+' instr '+w,x/(r[0]*s)) for w,x in zip('uk',k)]
print(open('/proc/loadavg').read().strip(),flush=True)
MODE=os.environ.get('MODE','both')
for t in range(turns):
    order=names[:]; random.shuffle(order)
    for n in order:
        p=start([f'{home}ab/bin/{n}/notes0'],NENV(9482),9482); time.sleep(.3); load(9482,'/api/notes/n5',32,1)
        for tag,path in (('healthz','/healthz'),('note','/api/notes/n5'),('list','/api/notes')): perf(n,p,9482,tag,path,32,2)
        p.terminate(); p.wait()
    ps=[]; random.shuffle(order)
    for k,n in enumerate(order): ps.append((n,start([f'{home}ab/bin/{n}/notes0'],NENV(9520+k),9520+k),k))
    from concurrent.futures import ThreadPoolExecutor as T
    with T(9) as x: list(x.map(lambda z: load(9520+z[2],'/api/notes',30,2),ps))
    for w in (15,15):
        time.sleep(w)
        for n,b,k in ps: note(n,f'idle after burst KB +{w if w not in [] else 0}{"" if len(got.get("idle after burst KB +15",{}).get(n,[]))<=t*2 else ""}',dirty(b.pid))
    for n,b,k in ps: b.terminate()
    for n,b,k in ps: b.wait()
    print(open('/proc/loadavg').read().strip(),flush=True)
for k,v in got.items():
    base=S.median(v[names[0]]); print(f'{k:26}',f'{base:g} [{min(v[names[0]]):g}-{max(v[names[0]]):g}]',*(f'{n} {S.median(v[n]):g} ({(S.median(v[n])/base-1)*100 if base else 0:+.1f}%)' for n in names[1:]),flush=True)
print('ALL',got)
