export type HelperStatus={name:string;label:string;lastRun:string;fault:string;enabled:boolean};
export const helperInventory:readonly HelperStatus[]=[
 {name:'build-keeper',label:'Ограничитель сборок',lastRun:'Нет данных',fault:'—',enabled:true},
 {name:'limit-readings',label:'Чтение лимитов',lastRun:'Нет данных',fault:'Исходник на хосте',enabled:true},
 {name:'limit-watch',label:'Наблюдатель лимитов',lastRun:'Нет данных',fault:'Исходник на хосте',enabled:true},
 {name:'agent-session-copy',label:'Копия сессий',lastRun:'Нет данных',fault:'—',enabled:true},
 {name:'release-reliability',label:'Надёжность релиза',lastRun:'Нет данных',fault:'—',enabled:true},
 {name:'main-compiles-mail',label:'Письмо о сборке main',lastRun:'Нет данных',fault:'—',enabled:true},
 {name:'fleet-agent-rules-sync',label:'Синхронизация правил',lastRun:'Нет данных',fault:'Исходник на хосте',enabled:true},
 {name:'cargo-target-sweep',label:'Очистка cargo target',lastRun:'Нет данных',fault:'Исходник на хосте',enabled:true},
 {name:'own-links-watch',label:'Наблюдатель ссылок',lastRun:'Нет данных',fault:'Перенесён из /tmp при установке',enabled:true},
 {name:'account-guard-copy',label:'Копия account guard',lastRun:'Нет данных',fault:'Исходник на хосте',enabled:true},
];
export const helperStorageKey='agent-herder.helper-switches';
export const helperEnabled=(helper:HelperStatus,switches:Readonly<Record<string,boolean>>):boolean=>switches[helper.name]??helper.enabled;
export const flipHelper=(switches:Readonly<Record<string,boolean>>,name:string):Record<string,boolean>=>({...switches,[name]:!switches[name]});
