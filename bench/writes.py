"""Writes of the two comparison apps in turns, one per lock turn: python3 writes.py <app> <pool>; run under machine measure."""
import json, os, subprocess, sys, time
W=os.environ['MOTE_WORK']; D='lane_scoreboard'; app,pool=sys.argv[1:3]
def sql(q): return subprocess.run(['podman','exec','-e','PGPASSWORD=lab','leanlab-pg','psql','-h','127.0.0.1','-p','55432','-U','postgres',D,'-Atc',q],capture_output=True,text=True,check=True).stdout.strip()
def others():
    return sum(sum(map(int,l.split()[1:9]))-int(l.split()[4])-int(l.split()[5]) for l in open('/proc/stat') if l[:3]=='cpu' and l[3]!=' ')
sql('truncate notes'); sql('checkpoint')
p=subprocess.Popen(['taskset','-c','0-1',W+'/lanes/scoreboard/bench/compare/target/resumed-trial-bins/'+app],env={'APP_LISTEN':'127.0.0.1:9873','APP_THREADS':'1','APP_DB_MAX':pool,'APP_DATABASE_URL':'postgres://postgres:lab@127.0.0.1:55432/'+D},stderr=subprocess.DEVNULL)
try:
    time.sleep(.7)
    drive=subprocess.Popen(['taskset','-c','4,6',W+'/next/target/release/load','127.0.0.1:9873','drive','POST:/api/notes','128','3','2'],stdout=subprocess.PIPE,text=True)
    a=others(); time.sleep(1.2); seen=sql("select coalesce(wait_event_type||'/'||wait_event,state), count(*) from pg_stat_activity where datname=current_database() and pid<>pg_backend_pid() group by 1 order by 2 desc").replace('\n',' '); time.sleep(1); b=others()
    o=json.loads([l for l in drive.communicate()[0].splitlines() if l[0]=='{'][-1])
    print(app,'pool',pool,'rps',o['rps'],'p50_us',o['p50_us'],'p99_us',o['p99_us'],'errors',o['errors'],'all_cpus_busy',round((b-a)/100/2.2,1),'| PostgreSQL:',seen,flush=True)
finally: p.terminate(); p.wait()
