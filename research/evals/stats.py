'''stats.py <iteration>: every run's numbers, and the ratio with/without the skill per task and as a geometric mean. Expects runs 1 to 4.'''
import json,glob,statistics as st,math
import pathlib,sys
R=str(pathlib.Path(__file__).parent/sys.argv[1])+'/'
tasks=['reading-list-app','mcp-and-ai-streaming','webhook-relay-jobs','room-booking','file-drop']
def load(t,a):
    out=[]
    for n in range(1,5):
        d=R+f'{t}/{a}/run-{n}/'; g=json.load(open(d+'grading.json')); x=json.load(open(d+'timing.json')); out.append({**g['metrics'],**{k:x[k] for k in('total_duration_seconds','turns','output','total_tokens','cost_usd','exit','skill_loaded','cache_read','cache_write')},'pass':g['summary']['passed'],'tot':g['summary']['total']})
    return out
D={(t,a):load(t,a) for t in tasks for a in('with_skill','without_skill')}
for t in tasks:
    for a in('with_skill','without_skill'):
        x=D[t,a]; print(t,a,'pass',[(r['pass'],r['tot']) for r in x],'exit',{r['exit'] for r in x},'skill',{r['skill_loaded'] for r in x})
        for k in('idle_after_use_kb','idle_fresh_kb','pg_conns_after_use','clean_build_s','edit_build_s','binary_kb','crates','rust_lines','cost_usd','total_duration_seconds','total_tokens','output','turns','kb_per_live_client','kb_per_stream','upload_peak_kb'):
            v=[r.get(k) for r in x]
            if all(i is None for i in v): continue
            print('   ',k,[round(i,2) if i is not None else None for i in v])
print('RATIOS with/without, per task, geometric mean')
for k in('idle_after_use_kb','clean_build_s','edit_build_s','binary_kb','cost_usd','total_duration_seconds','total_tokens','output','turns'):
    r=[st.mean(q.get(k) or float('nan') for q in D[t,'with_skill'])/st.mean(q.get(k) or float('nan') for q in D[t,'without_skill']) for t in tasks]
    print(k,[round(i,2) for i in r],round(math.exp(st.mean(math.log(i) for i in r)),2),'means',round(st.mean(st.mean(q[k] for q in D[t,'with_skill']) for t in tasks),2),round(st.mean(st.mean(q[k] for q in D[t,'without_skill']) for t in tasks),2))
