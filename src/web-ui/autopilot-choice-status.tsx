import * as React from "react";

type Target = { hostId: string; harness: string; sessionId: string };
type ChoiceStatus = {target: Target & {instanceRef:string}; message:string};
const MESSAGE = "Автопилот ждёт вашего выбора. Ответьте в этом чате, и он продолжит.";
const sameTarget = (left:Target, right:Target) => left.hostId===right.hostId && left.harness===right.harness && left.sessionId===right.sessionId;

export function decodeChoiceStatus(value:unknown, target:Target):ChoiceStatus|undefined {
  const receipt=value as ChoiceStatus|undefined;
  if (receipt?.target && sameTarget(receipt.target,target) && typeof receipt.target.instanceRef==="string" && receipt.target.instanceRef.trim() && receipt.message===MESSAGE)
    return receipt;
  return undefined;
}

export async function readChoiceStatus(target:Target, signal:AbortSignal, fetcher:typeof fetch=fetch):Promise<ChoiceStatus|undefined> {
  if(signal.aborted)return undefined;
  const url=`/api/autopilot/sessions/${encodeURIComponent(target.harness)}/${encodeURIComponent(target.sessionId)}/choice-status?hostId=${encodeURIComponent(target.hostId)}`;
  try {
    const response=await fetcher(url,{method:"GET",credentials:"same-origin",cache:"no-store",signal});
    if(!response.ok||signal.aborted)return undefined;
    const data=await response.json();
    return signal.aborted?undefined:decodeChoiceStatus(data,target);
  } catch { return undefined; }
}

export function AutopilotChoiceStatusView({target,state}:{target:Target;state?:ChoiceStatus}) {
  return state&&sameTarget(state.target,target)?<p className="cached-view-notice" role="status">{state.message}</p>:null;
}

export function AutopilotChoiceStatus({target}:{target:Target}) {
  const [state,setState]=React.useState<ChoiceStatus>();
  const {hostId,harness,sessionId}=target;
  React.useEffect(()=>{
    const controller=new AbortController();
    let pending=false;
    setState(undefined);
    const read=async()=>{
      if(pending||controller.signal.aborted)return;
      pending=true;
      try{
        const signal=AbortSignal.any([controller.signal,AbortSignal.timeout(5_000)]);
        const next=await readChoiceStatus({hostId,harness,sessionId},signal);
        if(!controller.signal.aborted)setState(next);
      }finally{pending=false;}
    };
    void read();
    const timer=setInterval(()=>void read(),10_000);
    return()=>{controller.abort();clearInterval(timer);};
  },[hostId,harness,sessionId]);
  return <AutopilotChoiceStatusView target={target} state={state}/>;
}
