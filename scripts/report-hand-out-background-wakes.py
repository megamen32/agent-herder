#!/usr/bin/env python3
"""Read an OpenCode v2 DB snapshot; report only aggregate turnover and usage."""
import argparse
import collections
import datetime as dt
import json
from pathlib import Path
import re
import sqlite3

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--db", type=Path, required=True)
parser.add_argument("--end", type=dt.datetime.fromisoformat, required=True)
parser.add_argument("--hours", type=int, default=72)
args = parser.parse_args()
if args.end.tzinfo is None or args.hours <= 0:
    parser.error("use an explicit offset on --end and positive --hours")
end = args.end
start = end - dt.timedelta(hours=args.hours)
start_ms, end_ms = (int(t.timestamp() * 1000) for t in (start, end))
c = sqlite3.connect(args.db.resolve().as_uri() + "?mode=ro", uri=True)
c.execute("BEGIN")
sessions=c.execute("SELECT id FROM session_v2 WHERE title LIKE 'hand-out · %' AND time_updated>=? AND time_created<?",(start_ms,end_ms)).fetchall()
n=collections.Counter(); by_model=collections.defaultdict(collections.Counter)
def final(mid):
    text=''.join(json.loads(raw).get('text','') for raw, in c.execute("SELECT data FROM session_part WHERE message_id=? AND type='text' ORDER BY ordinal",(mid,))).strip()
    if text.startswith('```'):
        text=re.sub(r'^```(?:json)?\s*|\s*```$', '', text, flags=re.I)
    try: obj=json.loads(text)
    except ValueError: return False
    return isinstance(obj,dict) and obj.get('outcome') in ('done','waits') and isinstance(obj.get('result'),str)
for sid, in sessions:
    if c.execute("SELECT 1 FROM session_message WHERE session_id=? AND type='synthetic' AND time_created>=? AND time_created<? AND json_extract(data,'$.metadata.source')='shell' LIMIT 1",(sid,start_ms,end_ms)).fetchone() is None: continue
    n['sessions_with_shell_notifications']+=1
    closing=False
    candidate=None
    last_response=None
    count=0
    at_idle = False
    for mid,typ,ts,raw in c.execute("SELECT id,type,time_created,data FROM session_message WHERE session_id=? AND time_created<? ORDER BY seq",(sid,end_ms)):
        d=json.loads(raw)
        if typ=='idle':
            if candidate and candidate[0] and candidate[1]:
                n['confirmed_windows']+=1
                count+=1
                for m,usage in candidate[2].items(): by_model[m].update(usage)
            if last_response is not None: closing=last_response
            last_response=None
            candidate=None
            at_idle = True
        elif typ=='user':
            closing=False
            candidate=None
            last_response=None
            at_idle = False
        elif typ=='synthetic':
            md=d.get('metadata',{})
            shell=md.get('source')=='shell' and md.get('jobID') and md.get('state') in ('completed','failed','cancelled')
            if at_idle and candidate is None and last_response is None and closing and shell and start_ms<=ts<end_ms:
                candidate=[True,False,collections.defaultdict(collections.Counter)]
            elif candidate is None:
                # Not a window started by a shell notification after an idle boundary.
                last_response=False
            at_idle = False
        elif typ in ('assistant','compaction'):
            at_idle = False
            if typ=='assistant':
                last_response=d.get('finish')=='stop' and final(mid)
            if candidate:
                if typ=='assistant': candidate[1]=True
                model=d.get('model') or {}
                key=(model.get('providerID'),model.get('id'))
                use=candidate[2][key]
                use['recorded_cost']+=d.get('cost') or 0
                use['records']+=1
                tok=d.get('tokens') or {}
                for name in ('input','output','reasoning'): use[name]+=tok.get(name) or 0
                for name in ('read','write'): use['cache_'+name]+=(tok.get('cache') or {}).get(name) or 0
    if count: n['affected_sessions']+=1
print(start.isoformat(), end.isoformat(), f"hand-out sessions: {len(sessions)}", dict(n))
total = collections.Counter()
for use in by_model.values():
    total.update(use)
print('total', dict(total))
for model,use in sorted(by_model.items(),key=str): print(model,dict(use))
