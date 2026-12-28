pub(super) const ADAPTER: &str = r##"import base64,hashlib,json,os,sys,time
harness=os.environ['AHAP_HARNESS']
profile=os.environ.get('AHAP_BROWSER_PAGE_ID', harness)
home=os.environ['HOME']
trace=os.path.join(home,'native.jsonl')
def records():
 if not os.path.exists(trace): return []
 with open(trace) as stream: return [json.loads(line) for line in stream]
def messages(native):
 return [row['message'] for row in records() if row['method']=='sendMessage' and row['profile']==profile and row['harness']==harness and row['id']==native]
def session(native):
 if native=='missing': return None
 return {'id':'different-native' if native=='wrong-id' else native,
         'harness':'foreign-provider' if native=='wrong-harness' else harness,
         'status':'idle','cwd':'/native/observed-cwd','meta':{'nativeStateObserved':True}}
for line in sys.stdin:
 r=json.loads(line); method=r['method']; p=r.get('params',{})
 row={'method':method,'harness':harness,'profile':profile,'id':p.get('id')}
 if method=='initialize':
  value={'harness':harness,'capabilities':{'methods':['init','getSession','listSessions','getSessionMessages','sendMessage','createSession'],'deliveryModes':['queue']}}
  if profile in ('uploads','direct-only'): value['capabilities']['nativeProtocol']='direct-cdp'
  if profile in ('uploads','flag-only'): value['capabilities']['browserFeatures']={'attachments':True}
  if profile=='model-switch': value['capabilities']['browserFeatures']={'modelSwitch':True}
 elif method=='init': value=None
 elif method=='getSession': value=session(p['id'])
 elif method=='listSessions': value=[session('existing-native')]
 elif method=='getSessionMessages': value=messages(p['id'])
 elif method=='sendMessage':
  assert p['id']=='existing-native' or (profile in ('uploads','model-switch') and p['id']=='created-native')
  assert p['options']['queue'] is True and p['options']['activeTurnOnly'] is False
  assert p['options']['inputId']
  row['model']=p['options'].get('model')
  mid=profile+'-message-'+str(len(messages(p['id'])))
  row['message']={'id':mid,'role':'user','text':p['options']['message']}
  if 'attachments' in p['options']:
   assert profile=='uploads'
   row['files']=[[f['name'],f['mime_type'],hashlib.sha256(base64.b64decode(f['data_base64'],validate=True)).hexdigest()] for f in p['options']['attachments']]
  value={'ok':True,'admitted':True,'nativeInputMessageId':mid,
         'inputId':p['options']['inputId'],'sessionId':p['id'],'harness':harness}
 elif method=='createSession':
  row['model']=p['options'].get('model')
  assert profile in ('uploads','tab-limit','model-switch') and 'attachments' not in p['options']
  if profile=='tab-limit':
   # Live 20.12: a full ChatGPT profile waits for a tab, then asks the owner.
   time.sleep(50)
   blocker={'route':'/c/leased','state':'leased','tab_id':7,'title':'busy'}
   with open(trace,'a') as stream: stream.write(json.dumps(row)+'\n')
   print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'ChatGPT tab limit reached',
    'data':{'outcome':'not_submitted','reason':'chatgpt_tab_limit','ask':True,'details':{'limit':8,'open':8,'manual_tabs':0,
    'waited_seconds':50,'oldest':blocker,'blockers':[{'route':'/','state':'anchor','tab_id':1,'title':'anchor'},blocker]}}}}),flush=True)
   continue
  value={'id':'created-native','harness':harness}
 else: raise AssertionError('Unexpected AHAP method '+method)
 with open(trace,'a') as stream: stream.write(json.dumps(row)+'\n')
 if method=='sendMessage' and p['options']['message']=='lose receipt': sys.exit(0)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':value}),flush=True)
"##;
// A loopback OpenCode v2 consumer. Its history records only actual prompt POSTs.
pub(super) const OPENCODE_HTTP: &str = r#"
from http.server import BaseHTTPRequestHandler, HTTPServer
import json

native = 'ses_mesh_fixture'
path = '/api/session/' + native
messages = []
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, data):
        body = json.dumps(data).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path == '/openapi.json':
            self.reply({'openapi':'3.1.0','paths':{'/api/session':{'get':{},'post':{}},'/api/event':{'get':{}}}})
        elif self.path == path:
            self.reply({'id':native,'projectID':'fixture','time':{'created':1,'updated':2,'idle':2},
                        'location':{'directory':'/fixture'}})
        elif self.path == path + '/message':
            self.reply({'data':messages})
        else:
            self.send_error(404)
    def do_POST(self):
        if self.path != path + '/prompt':
            return self.send_error(404)
        data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        assert data['delivery'] == 'queue' and data['metadata']['agentHerderInputId']
        mid = 'msg_fixture' + str(len(messages))
        messages.append({'id':mid,'type':'user','text':data['text'],'time':{'created':2}})
        self.reply({'data':{'id':mid,'sessionID':native,'delivery':'queue'}})
server = HTTPServer(('127.0.0.1', 0), Handler)
print(server.server_port, flush=True)
server.serve_forever()
"#;
