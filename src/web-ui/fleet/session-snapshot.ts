export type FleetSessionSnapshot<T> = {
 hostId:string;
 sessions:T[];
 complete:boolean;
 limited?:boolean;
 stale:boolean;
 hasPrevious:boolean;
};

export function failedSessionSnapshot<T>(
 previous:FleetSessionSnapshot<T>|null,
 hostId:string,
):FleetSessionSnapshot<T>{
 if(previous?.hostId===hostId)return {...previous,complete:false,stale:true,hasPrevious:true};
 return {hostId,sessions:[],complete:false,stale:true,hasPrevious:false};
}
