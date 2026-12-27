#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
home=Path(os.environ['CODEX_HOME'])
styles={'preserve':'openai','quota-reset':'openai','uncertain':'openai','disabled':'openai',
        'held':'openai','old-interrupt':'openai','manual-release':'openai','explicit-legacy':'openai',
        'unknown-quota':'retired','pending-question':'openai',
        'legacy-uncertain':'openai','outside-cohort':'openai','foreign-project':'openai'}
if (home/'new-native-chats').exists():
 styles.update(dict.fromkeys(('first','later-page','old','changed','completed','held-new','stale'),'openai'))
workspace_mode=(home/'workspace-mode').exists()
if workspace_mode:
 styles.update(dict.fromkeys(('fresh','healthy','legacy-fallback','late-fallback','rerouted','sibling','outside-cohort','held-new'),'opencodex'))
 styles.update(dict.fromkeys(('reviewed-'+str(i) for i in range(10)), 'openai'))
 styles['other-provider']='openai'
 styles['missing-provider']=None
loaded={}
started=int((home/'fake-codex').stat().st_mtime)-10
def cwd(target):
 if workspace_mode:
  if target in ('fresh','healthy','legacy-fallback','late-fallback','rerouted','other-provider','held-new'): return str(home/'transferred')
  if target in ('sibling','outside-cohort'): return str(home/'transferred-old')
 if target=='later-page': return str(home/'deep-workspace')
 if target=='foreign-project': return str(home/'other-project')
 return str(home/'unverified-route') if target=='unknown-quota' else str(home)
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 m,p=r['method'],r.get('params',{})
 target=p.get('threadId')
 if target=='foreign-project': (home/'touched-foreign-project').touch()
 sent=home/('sent-'+target) if target else None
 starts=sent.read_text().splitlines() if sent and sent.exists() else []
 previous='prior-'+target if target else None
 provider=loaded.get(target,styles.get(target))
 model='old-model' if provider=='retired' else 'gpt-fixture'
 item={'id':'user-'+target,'type':'userMessage','content':[{'type':'text','text':'fixture work'}]} if target else None
 kind='failed' if target in ('quota-reset','unknown-quota') else 'interrupted'
 if target in ('completed','healthy') or (target=='changed' and (home/'changed-observed').exists()): kind='completed'
 old={'id':previous,'status':kind,'startedAt':started,
      'completedAt':started+1 if kind=='failed' else None,'itemsView':'full','items':[item]}
 if kind=='failed':
  old['error']={'message':'quota','codexErrorInfo':'usageLimitExceeded'}
 if target in ('old-interrupt','manual-release','explicit-legacy','held'):
  # A later native userMessage has a caller-supplied clientId, including on automated input.
  item['clientId']='input-'+target
  old.update(status='failed',completedAt=started+1,
             error={'codexErrorInfo':{'responseTooManyFailedAttempts':{'httpStatusCode':429}}})
 if target=='stale':
  # Listed as fresh, yet its last work ended three hours ago.
  old.update(status='failed',startedAt=started-10800,completedAt=started-10799,
             error={'codexErrorInfo':{'responseTooManyFailedAttempts':{'httpStatusCode':429}}})
 turns=[old]
 if starts and target!='uncertain':
  added={'id':'recovered-'+target,'status':'inProgress','startedAt':int(time.time()),
         'itemsView':'summary','items':[{'id':'user-resumed','type':'userMessage','clientId':starts[0]}]}
  turns.append(added)
 active=len(turns)==2
 thread={'id':target,'cwd':cwd(target),'source':'cli','modelProvider':provider,'model':model,
         'status':{'type':'active','activeFlags':[]} if active else {'type':'idle' if target in loaded else 'notLoaded'},
         'turns':turns}
 if m=='initialize': v={'codexHome':str(home)}
 elif m=='thread/read':
  v={'thread':thread} if target in styles else {}
  if target=='preserve': (home/'probed-preserve').touch()
  if target=='old': (home/'probed-old').touch()
 elif m=='thread/list' and p.get('cwd') is None:
  (home/'listed').touch()
  assert p['sortKey']=='updated_at' and p['sortDirection']=='desc' and p['archived'] is False
  assert p['modelProviders']==[] and 'subAgentThreadSpawn' in p['sourceKinds']
  cursor=p.get('cursor')
  rows=[('held-new',started-2),('first',started),('completed',started-1),('stale',started-1)] if cursor is None else [
        ('later-page',started-4),('changed',started-3),('old',started-3*86400)]
  if workspace_mode:
   rows=[('sibling',started),('outside-cohort',started),('legacy-fallback',started)] if cursor is None else [
         ('healthy',started),('late-fallback',started),('rerouted',started),('fresh',started),('other-provider',started),('held-new',started)]
  assert cursor in (None,'next-page')
  v={'data':[{'id':x,'updatedAt':updated} for x,updated in rows],'nextCursor':'next-page' if cursor is None else None}
 elif m=='thread/list':
  page=int(p.get('cursor') or 0)
  if p['cwd']==cwd('later-page') and page<16:
   assert p['sortKey']=='updated_at' and p['sortDirection']=='desc'
   v={'data':[{'id':f'recent-{page}-{i}','cwd':p['cwd'],'source':'cli','status':{'type':'idle'}}
              for i in range(p['limit'])], 'nextCursor':str(page+1)}
  else:
   v={'data':[{'id':x,'cwd':cwd(x),'source':'cli','status':{'type':'idle' if x in loaded else 'notLoaded'}}
              for x in styles if cwd(x)==p.get('cwd')], 'nextCursor':None}
 elif m=='thread/turns/list' and target in styles:
  v={'data':[dict(turns[-1],itemsView=p.get('itemsView','summary'))],'nextCursor':None}
  if target=='changed': (home/'changed-observed').touch()
 elif m=='thread/goal/get':
  if target in styles: v={'goal':None}
  else:
   code=-32603 if target=='ses_Offline' else -32600
   message='reader unavailable' if target=='ses_Offline' else 'thread not found: '+('other' if target=='ses_WrongMiss' else target)
   print(json.dumps({'id':r['id'],'error':{'code':code,'message':message}}),flush=True)
   continue
 elif m=='thread/queue/list' and target in styles: v={'data':[],'nextCursor':None}
 elif m=='thread/loaded/list': v={'data':list(loaded),'nextCursor':None}
 elif m=='thread/items/list' and target in styles:
  v={'data':[{'turnId':t['id'],'item':i} for t in turns for i in t['items']],'nextCursor':None}
 elif m=='account/rateLimits/read':
  v={'rateLimits':{'limitId':'codex','primary':{'usedPercent':25,'resetsAt':int(time.time())+1200},
                   'secondary':{'usedPercent':30,'resetsAt':int(time.time())+1200}}}
 elif m=='account/read':
  v={'account':{'type':'chatgpt'},'requiresOpenaiAuth':True}
 elif m=='config/read':
  v={'config':{'model_provider':'openai','model_providers':{},
               'openai_base_url':'http://127.0.0.1:1' if p.get('cwd')==cwd('unknown-quota') else None}}
 elif m=='thread/resume' and target in styles:
  if target=='late-fallback':
   registry=home/'unfinished-sessions.json'
   saved=json.loads(registry.read_text())
   saved['sessions'].append({'harness':'codex','sessionId':target,'state':'active','quotaRecovery':{'state':'waiting'}})
   registry.write_text(json.dumps(saved))
  with (home/('attach-'+target)).open('a') as out: out.write(json.dumps(p)+'\n')
  loaded[target]=p.get('modelProvider',provider)
  if target=='rerouted': loaded[target]='openai'
  effective_model=p.get('model',model)
  v={'thread':dict(thread,modelProvider=loaded[target],model=effective_model,status={'type':'idle'}),
     'model':effective_model,'modelProvider':loaded[target],'cwd':cwd(target)}
 elif m=='turn/start' and target in styles:
  with (home/'send-order').open('a') as order: order.write(target+'\n')
  with sent.open('a') as out: out.write(p['clientUserMessageId']+'\n')
  assert target in loaded
  v={'turn':{'id':'recovered-'+target,'status':'inProgress'}} if target!='uncertain' else {}
 else: raise RuntimeError('unexpected '+m)
 print(json.dumps({'id':r['id'],'result':v}),flush=True)
