#!/usr/bin/env python3
# Recorder for a local check of the Claude limit handover.
# Reads herder's own files only: no model, no network, no key, no message texts. One JSON line a minute.
# Stop: systemctl --user stop limit-watch
import json,os,sys,time
H=os.path.expanduser('~'); D=os.environ.get('LIMIT_WATCH_LOG_DIR', H+'/.local/state/agent-herder/limit-watch')
A=os.environ.get('LIMIT_WATCH_AUTHORITY', '').rstrip('/')+'/'
OFF={}
def tryit(f):
    try: return f()
    except Exception as e: return {'error':(type(e).__name__+': '+str(e))[:200]}
def fresh(p,back=0):
    size=os.path.getsize(p); old=OFF.get(p,max(0,size-back))
    if size<old: old=0
    with open(p,'rb') as f: f.seek(old); b=f.read(size-old)
    cut=b.rfind(b'\n')+1; OFF[p]=old+cut
    for l in b[:cut].splitlines():
        try: yield json.loads(l)
        except ValueError: pass
def limits():
    p=H+'/.cache/agent-herder/claude-limit.json'
    return {'at':int(os.path.getmtime(p)),'windows':json.load(open(p))['windows']}
SEEN={}
def ticks():
    # finished runs of limit-handover, each with the coordinator's limit it saw; the newest runs stand in the jobs file
    out=[]
    for v in jobs(json.load(open(A+'state.workflow-jobs.json'))):
        if not v['request_key'].startswith('limit-handover:') or SEEN.get(v['id'])==v['state']: continue
        SEEN[v['id']]=v['state']
        m=v['metadata'] or {}; g=m.get('journal') or (v['result'].get('journal') if isinstance(v.get('result'),dict) else {}) or {}
        r=((g.get('1:herder') or {}).get('settlement') or {}).get('result') or {}
        x=r.get('value') if isinstance(r.get('value'),dict) else {}
        out.append({'at':time.strftime('%T',time.localtime(v['created_at_ms']/1000)),'state':v['state'],'result':str(v.get('result'))[:20],'error':str(v.get('error') or r.get('error') or '')[:160],'limit':x.get('limit')})
    return out
def handover():
    out=[]
    for r in json.load(open(A+'state.workflows.json'))['herder_workflows_v2']['state']:
        if r['workflow']!='limit-handover' or r['key']=='config': continue
        v=r['value']
        out.append({'seat':r['key'],'session':v} if not isinstance(v,dict) else {'key':r['key'][-13:],'revision':r['revision'],'reportChars':len(v.get('report') or ''),**{k:v.get(k) for k in('phase','child','rounds','failures','retryAt')}})
    return out
def jobs(v):
    if isinstance(v,dict) and 'request_key' in v and 'metadata' in v: yield v
    elif isinstance(v,(dict,list)):
        for x in (v.values() if isinstance(v,dict) else v): yield from jobs(x)
def asks():
    # work out with models right now: item, instance, model
    out=[]
    for j in jobs(json.load(open(A+'state.workflow-jobs.json'))):
        w=j['request_key'].split(':')[0]
        for p in ((j.get('result') or {}).get('pending') or [] if isinstance(j.get('result'),dict) else []):
            a=p.get('args') or {}
            if p.get('kind')!='agent.ask': continue
            q=(j['result'].get('dispatch') or {}).get(p['key']) or {}
            out.append([w,j['id'][-6:],p['key'],str(a.get('prompt','')).split(':')[0][:60],q.get('instance') or a.get('instance'),q.get('model') or a.get('model'),str(q.get('session_ref'))[8:20],'try '+str(q.get('attempts')),str(q.get('delivery_key')).split(':')[-1],'ended' if q.get('terminal_turn') else 'open',str(q.get('refusal') or '')[:80]])
    return sorted(out)
def claude():
    w=os.environ.get('CLAUDE_WORKER_DIR', H+'/.claude/herder-workers'); now=time.time(); out=[]
    for n in os.listdir(w):
        d=w+'/'+n
        if os.path.isdir(d):
            m=max([os.path.getmtime(d+'/'+f) for f in os.listdir(d)] or [0])
            if now-m<300: out.append([n[:8],int(now-m)])
    return out
def items():
    d=H+'/.local/state/agent-herder/channels/topics/'; out=[]
    for n in sorted(os.listdir(d)):
        if n.endswith('.jsonl'):
            for v in fresh(d+n):
                if v.get('type')=='task' and ({'state','assignee','answer','route'}&set(v)): out.append({'topic':n[:-6],**{k:str(v[k])[:160] for k in('id','at','from','state','assignee','route','note') if k in v}})
    return out
def one(): return {'t':time.strftime('%F %T'),'limits':tryit(limits),'ticks':tryit(ticks),'handover':tryit(handover),'asks':tryit(asks),'claude':tryit(claude),'items':tryit(items)}
if __name__=='__main__':
    if not os.environ.get('LIMIT_WATCH_AUTHORITY'):
        sys.exit('Set LIMIT_WATCH_AUTHORITY to the local owner authority directory')
    os.makedirs(D, mode=0o700, exist_ok=True)
    os.umask(0o077)
    while True:
        a=time.time(); v=one(); v['ms']=int((time.time()-a)*1000)
        if sys.argv[1:]==['once']: print(json.dumps(v,ensure_ascii=False)); break
        with open(D+'/log.jsonl','a') as f: f.write(json.dumps(v,ensure_ascii=False)+'\n')
        time.sleep(max(5,60-(time.time()-a)))
