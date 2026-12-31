export type AutocontinueHarness = string;
export type WebSessionAutostartHarness = {harness:AutocontinueHarness;enabled:boolean;source:'harness'|'global'|'default';updatedAt?:string};
type ReadSettings = <T>(path:string,init?:RequestInit)=>Promise<T>;

function verified(value:WebSessionAutostartHarness,harness:AutocontinueHarness):WebSessionAutostartHarness {
 if(value?.harness!==harness||typeof value.enabled!=='boolean')throw new Error('Получены настройки другой среды');
 return value;
}
export async function loadAutocontinueHarnesses(read:ReadSettings,harnesses:readonly string[]):Promise<{settings:Partial<Record<AutocontinueHarness,WebSessionAutostartHarness>>;failed:AutocontinueHarness[]}> {
 const results=await Promise.allSettled(harnesses.map(async harness=>verified(await read<WebSessionAutostartHarness>(`/api/session-autostart/harnesses/${encodeURIComponent(harness)}`),harness)));
 const settings:Partial<Record<AutocontinueHarness,WebSessionAutostartHarness>>={},failed:AutocontinueHarness[]=[];
 results.forEach((result,index)=>{const harness=harnesses[index]!;if(result.status==='fulfilled')settings[harness]=result.value;else failed.push(harness);});
 return {settings,failed};
}
export async function saveAutocontinueHarness(read:ReadSettings,harness:AutocontinueHarness,enabled:boolean):Promise<WebSessionAutostartHarness> {
 return verified(await read<WebSessionAutostartHarness>(`/api/session-autostart/harnesses/${encodeURIComponent(harness)}`,{method:'PUT',body:JSON.stringify({enabled})}),harness);
}
