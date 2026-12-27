#!/usr/bin/env python3
"""copies.py [turns] [secs]: 1, 2 and 4 copies of notes, a P-core and a generator core each, against the same PostgreSQL.
Shows what loops on more cores could gain at best. For a machine with 8 P-cores (cpus 0-15) and E-cores (16-23): apps on
P-cores 0-3, generators on 4-7 (or GENCPUS), PostgreSQL on the E-cores (or PGCPUS). The connections, of clients
and to the database, are the same number in all. Prints one JSON line per run, with the processor time of each part and of everything else on the machine."""
import json, os, random, signal, subprocess, sys, time, statistics as S, socket
from scoreboard import affinity, lock, stop_run, timeout_run
root=os.path.dirname(os.path.dirname(os.path.abspath(__file__))); R=root+'/target/release/'
turns=int(sys.argv[1]) if len(sys.argv)>1 else 5; secs=float(sys.argv[2]) if len(sys.argv)>2 else 3
PGCPUS=os.environ.get('PGCPUS','16-23'); GENCPUS=os.environ.get('GENCPUS'); COPIES=[int(n) for n in os.environ.get('COPIES','1,2,4').split(',')]; OTHERS=float(os.environ.get('OTHERS','3')); HZ=os.sysconf('SC_CLK_TCK'); URL='postgres://postgres:lab@127.0.0.1:55432/'+os.environ.get('MOTE_DB','lane_scoreboard_ready_bench')
PATHS={k:v for k,v in {'cached':'/healthz','static':'/assets/app-1a2b3c4d.js','read':'/api/notes/n5','list':'/api/notes','write':'POST:/api/notes'}.items() if k in os.environ.get('WHAT','cached,static,read,list,write').split(',')}
DB=int(os.environ.get('DBCONNS','16')); CONNS=int(os.environ.get('CONNS','128'))
def cpu(pid):
    f=open(f'/proc/{pid}/stat').read().rsplit(')',1)[1].split(); return (int(f[11])+int(f[12]))/HZ
def cores(n):
    # The first n P-cores with their interrupts, which are not counted as the process's time. Halves are the two threads.
    out=0
    for l in open('/proc/stat').read().splitlines()[1:1+2*n]:
        f=[int(x) for x in l.split()[1:]]; out+=(sum(f[:3])+sum(f[5:8]))/HZ
    return out
def pgpid(): return int(subprocess.check_output(['podman','inspect','leanlab-pg','--format','{{.State.Pid}}']))
def tree(p):
    out=[p]
    for x in out: out+= [int(c) for c in open(f'/proc/{x}/task/{x}/children').read().split()]
    return out
def pgcpu():
    n=0
    for p in tree(PG):
        try: n+=cpu(p)
        except OSError: pass
    return n
def busy():
    f=[int(x) for x in open('/proc/stat').readline().split()[1:]]; return (sum(f[:3])+sum(f[5:8]))/HZ
def run(n,name):
    apps=[]; gens=[]
    try:
        for i in range(n):
            port=9700+i
            apps.append(subprocess.Popen(['taskset','-c',f'{2*i},{2*i+1}',R+'notes'],env={**os.environ,'APP_DATABASE_URL':URL,'APP_LISTEN':f'127.0.0.1:{port}','APP_DB_MAX':str(DB//n)},stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
        for i in range(n):
            for _ in range(200):
                try: socket.create_connection(('127.0.0.1',9700+i),1).close(); break
                except OSError: time.sleep(.01)
        # The database's processes appear with the first requests and take over the affinity of the server.
        a=[cpu(p.pid) for p in apps]; b,p0,c0=busy(),pgcpu(),cores(n)
        gens=[subprocess.Popen(['taskset','-c',GENCPUS or f'{8+2*i},{9+2*i}',R+'load',f'127.0.0.1:{9700+i}','drive',PATHS[name],str(CONNS//n),str(secs),'2'],stdout=subprocess.PIPE,text=True) for i in range(n)]
        got=[json.loads(g.communicate()[0]) for g in gens]
        took=secs+.2; app=sum(cpu(p.pid)-x for p,x in zip(apps,a))/took; pg=(pgcpu()-p0)/took; al=(busy()-b)/took; core=(cores(n)-c0)/took; gen=sum(g['generator_cpus'] for g in got)
    finally:
        for p in apps+gens:
            if p.poll() is None: p.terminate()
        for p in apps+gens:
            try: p.communicate(timeout=3)
            except subprocess.TimeoutExpired: p.kill(); p.communicate()
    r={'copies':n,'what':name,'rps':sum(g['rps'] for g in got),'p50_us':max(g['p50_us'] for g in got),'p99_us':max(g['p99_us'] for g in got),'errors':sum(g['errors'] for g in got),'app_cpus':round(app,2),'app_cores_busy':round(core,2),'pg_cpus':round(pg,2),'generator_cpus':round(gen,2),'other_cpus':round(al-app-pg-gen,2),'load':open('/proc/loadavg').read().split()[0]}
    r['disturbed']=r['other_cpus']>=OTHERS
    print(json.dumps(r),flush=True); return r
if __name__=='__main__':
    if not (0 < secs <= 10 and turns > 0 and all(n in (1, 2, 4) and DB % n == 0 and CONNS % n == 0 for n in COPIES)):
        sys.exit("use 1, 2 or 4 copies, evenly divided connections, and 0 < secs <= 10")
    signal.signal(signal.SIGALRM, timeout_run)
    signal.signal(signal.SIGTERM, stop_run)
    PG=pgpid(); print(f'connections {CONNS}, {DB} to the database, PostgreSQL on {PGCPUS}, generators on {GENCPUS or "a P-core each"};',subprocess.check_output('uptime',text=True).strip(),flush=True)
    got={}
    for t in range(turns):
        plan=[(n,w) for n in COPIES for w in PATHS]; random.shuffle(plan)
        for n,w in plan:
            with lock():
                original={p:sorted(os.sched_getaffinity(p)) for p in tree(PG) if os.path.exists(f'/proc/{p}')}
                parts=[list(map(int,r.split('-'))) for r in PGCPUS.split(',')]
                cpus=sorted({n for r in parts for n in range(r[0],r[-1]+1)})
                signal.setitimer(signal.ITIMER_REAL, 42)
                try:
                    affinity(dict.fromkeys(original,cpus))
                    r=run(n,w)
                finally:
                    signal.setitimer(signal.ITIMER_REAL, 0)
                    affinity({p:original.get(p,original[PG]) for p in tree(PG)})
                got.setdefault((w,n),[]).append(r)
    for w in PATHS:
        base=S.median(x['rps'] for x in got[w,COPIES[0]])
        for n in COPIES:
            v=got[w,n]; m=lambda k:S.median(x[k] for x in v)
            print(f"{w:7} x{n}  {m('rps'):9.0f}/s  {m('rps')/base:4.2f}x  p50 {m('p50_us'):6.0f}  p99 {m('p99_us'):6.0f} us  app {m('app_cpus'):4.2f} (its cores {m('app_cores_busy'):4.2f})  pg {m('pg_cpus'):4.2f}  generator {m('generator_cpus'):4.2f}  other {m('other_cpus'):4.2f} cpus  (range {min(x['rps'] for x in v):.0f}-{max(x['rps'] for x in v):.0f})")
    print(subprocess.check_output('uptime',text=True).strip())
