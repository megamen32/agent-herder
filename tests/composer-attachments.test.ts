import {describe,it,expect,vi} from 'vitest';
import {canEditQueuedEntry,attachmentControls,attachmentsBlocked,attachmentBudgetError,sameAttachmentOwner,planComposerAttachments,photoDimensions,uploadComposerAttachments,shrinkComposerPhoto,photoHeader,photoDecodeDimensions} from '../src/web-ui/composer-queue.js';
const target={hostId:'h',harness:'same-harness',sessionId:'s'};
const declared={target,instanceRef:'i',sessionRef:'r',maxBytes:2*1024*1024,maxFiles:16,available:true,imageInput:true,fileInput:false};
describe('composer attachment delivery is selected-owner evidence',()=>{
  it('requires an exact verified session and explicit supported flags',()=>{
    const ok=attachmentControls(declared,target,true);
    expect(ok).toEqual({target,instanceRef:'i',sessionRef:'r',maxBytes:2*1024*1024,maxFiles:16,imageInput:true,fileInput:false});
    for(const evidence of [undefined,null,{}, {...declared,available:false},{...declared,instanceRef:''},{...declared,target:{...target,hostId:'other'}},{...declared,target:{...target,sessionId:'other'}}]){
      const denied=attachmentControls(evidence,target,true);
      expect(denied.imageInput).toBe(false);expect(denied.fileInput).toBe(false);
    }
    expect(attachmentControls(declared,target,false).imageInput).toBe(false);
    expect(attachmentControls({...declared,imageInput:'yes'},target,true).imageInput).toBe(false);
  });
  it('reports the aggregate budget and maintains the same owner on refresh',()=>{
    const ok=attachmentControls(declared,target,true);
    expect(sameAttachmentOwner(ok,attachmentControls({...declared},target,true))).toBe(true);
    expect(sameAttachmentOwner(ok,attachmentControls({...declared,sessionRef:'other'},target,true))).toBe(false);
    expect(attachmentBudgetError(ok,[1024*1024,1024*1024])).toBeUndefined();
    expect(attachmentBudgetError(ok,[2*1024*1024,1])).toContain('2 МБ');
    expect(attachmentBudgetError(ok,Array(17).fill(1))).toContain('16');
    expect(attachmentControls({...declared,maxBytes:undefined},target,true).imageInput).toBe(false);
  });
  it('never silently drops attachments or sends to another target; text-only unaffected',()=>{
    const ok=attachmentControls(declared,target,true);
    expect(attachmentsBlocked(ok,target,[{kind:'image'}])).toBe(false);
    expect(attachmentsBlocked(ok,target,[{kind:'file'}])).toBe(true);
    expect(attachmentsBlocked(ok,{...target,hostId:'foreign'},[{}])).toBe(true);
    expect(attachmentsBlocked(ok,target,[{kind:'unknown'}])).toBe(true);
    expect(attachmentsBlocked(attachmentControls(undefined,target,true),target,[])).toBe(false);
  });
});

describe('photo resizing respects the existing owner budget',()=>{
  const M=1024*1024;
  const controls=attachmentControls(declared,target,true);
  const jpeg=(size:number)=>({size,type:'image/jpeg'});
  it('keeps fitting images, shrinks only supported still-image formats, and reserves existing/other file bytes',()=>{
    expect(planComposerAttachments(controls,[],[jpeg(M)],'image')).toEqual({kind:'ready',plan:[{action:'keep',maxBytes:M}]});
    expect(planComposerAttachments(controls,[M],[jpeg(5*M)],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:M}]});
    expect(planComposerAttachments(controls,[],[jpeg(5*M),{size:M,type:'image/png'}],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:M},{action:'keep',maxBytes:M}]});
    expect(planComposerAttachments(controls,[],[jpeg(5*M),jpeg(M/4)],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:7*M/4},{action:'keep',maxBytes:M/4}]});
    for(const [caps,prior,files,kind] of [
      [controls,[],[jpeg(5*M)],'file'],
      [{...controls,fileInput:true},[],[jpeg(5*M)],'file'],
      [{...controls,imageInput:false},[],[jpeg(M)],'image'],
      [controls,[],[{size:5*M,type:'image/gif'}],'image'],
      [controls,[2*M],[jpeg(5*M)],'image'],
      [controls,Array(16).fill(1),[jpeg(5*M)],'image'],
      [controls,[-1],[jpeg(5*M)],'image'],
      [controls,[],[jpeg(32*M)],'image'],
    ] as const) expect(planComposerAttachments(caps,prior,files,kind).kind).toBe('refuse');
  });
  it('plans oversized PNG and WebP only through the image picker, keeps fitting files',()=>{
    for(const type of ['image/png','image/webp']){
      expect(planComposerAttachments(controls,[M],[{size:5*M,type}],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:M}]});
      expect(planComposerAttachments({...controls,fileInput:true},[],[{size:5*M,type}],'file').kind).toBe('refuse');
      expect(planComposerAttachments(controls,[],[{size:M,type}],'image')).toEqual({kind:'ready',plan:[{action:'keep',maxBytes:M}]});
    }
  });
  it('reads oriented header dimensions and refuses animation or oversize before decode',()=>{
    const jpegHeader=(w:number,h:number)=>{
      const bytes=new Uint8Array([255,216,255,225,0,34,...Buffer.from('45786966000049492a0008000000010012010300010000000600000000000000','hex'),255,192,0,11,8,h>>8,h&255,w>>8,w&255,1,1,0x11,0]);
      return bytes;
    };
    const pngHeader=(animated:boolean)=>{
      const chunk=(name:string,data:Buffer)=>{const length=Buffer.alloc(4);length.writeUInt32BE(data.length);return Buffer.concat([length,Buffer.from(name),data,Buffer.alloc(4)])};
      const ihdr=Buffer.alloc(13);ihdr.writeUInt32BE(4000,0);ihdr.writeUInt32BE(3000,4);
      return Buffer.concat([Buffer.from([137,80,78,71,13,10,26,10]),chunk('IHDR',ihdr),...(animated?[chunk('acTL',Buffer.alloc(8))]:[]),chunk('IEND',Buffer.alloc(0))]);
    };
    const webpHeader=(animated:boolean)=>{
      const payload=Buffer.from([animated?2:0,0,0,0,0x9f,0x0f,0,0xb7,0x0b,0]);
      const head=Buffer.alloc(20);head.write('RIFF');head.writeUInt32LE(22,4);head.write('WEBP',8);head.write('VP8X',12);head.writeUInt32LE(payload.length,16);return Buffer.concat([head,payload]);
    };
    expect(photoHeader(jpegHeader(8000,6000),'image/jpeg')).toEqual({width:6000,height:8000,animated:false});
    expect(photoDecodeDimensions(photoHeader(jpegHeader(8000,6000),'image/jpeg'))).toEqual({width:1500,height:2000});
    expect(photoDecodeDimensions({width:8000,height:8000,animated:false})).toEqual({width:2000,height:2000});
    expect(()=>photoDecodeDimensions({width:8001,height:8000,animated:false})).toThrow();
    expect(photoHeader(pngHeader(false),'image/png')).toEqual({width:4000,height:3000,animated:false});
    expect(photoHeader(webpHeader(false),'image/webp')).toEqual({width:4000,height:3000,animated:false});
    for(const [bytes,type] of [[pngHeader(true),'image/png'],[webpHeader(true),'image/webp']] as const){
      expect(photoHeader(bytes,type).animated).toBe(true);
      expect(()=>photoDecodeDimensions(photoHeader(bytes,type))).toThrow(/Анимация/);
    }
    expect(()=>photoHeader(pngHeader(false),'image/jpeg')).toThrow();
  });
  it('limits longest edge without upscaling and keeps aspect ratio',()=>{
    expect(photoDimensions(4000,3000,2000)).toEqual({width:2000,height:1500});
    expect(photoDimensions(3000,4000,2000)).toEqual({width:1500,height:2000});
    expect(photoDimensions(640,480,2000)).toEqual({width:640,height:480});
  });
  it('refuses a spoofed JPEG MIME type before decoding other bytes',async()=>{
    const spoof=new File([new Uint8Array([137,80,78,71,13,10,26,10])],'not-jpeg.jpg',{type:'image/jpeg'});
    await expect(shrinkComposerPhoto(spoof,M)).rejects.toThrow('Содержимое файла не соответствует формату JPEG.');
  });
  it('fails the entire preparation before upload on failed resize or stale owner',async()=>{
    const photos=[new File([new Uint8Array(5*M)],'oriented.jpg',{type:'image/jpeg'}),new File([new Uint8Array(4*M)],'other.jpg',{type:'image/jpeg'})] as unknown as FileList;
    const send=vi.fn(async()=>({id:'never'})),saved=vi.fn();
    const good=(file:File)=>new File([new Uint8Array(M/2)],file.name,{type:'image/jpeg'});
    let count=0;
    await expect(uploadComposerAttachments(photos,controls,[],send,saved,{kind:'image',current:()=>controls,resize:async file=>{if(++count===2)throw Error('decode failed');return good(file)}})).rejects.toThrow('decode failed');
    expect(send).not.toHaveBeenCalled();expect(saved).not.toHaveBeenCalled();
    let stale=false;
    await expect(uploadComposerAttachments(photos,controls,[],send,saved,{kind:'image',current:()=>stale?undefined:controls,resize:async file=>{stale=true;return good(file)}})).rejects.toThrow();
    expect(send).not.toHaveBeenCalled();expect(saved).not.toHaveBeenCalled();
  });
});


describe("only local unsent queue text is editable",()=>{
  const ready={inputId:"fixture",sessionKey:"codex:s",hostId:"h",text:"local",mode:"queue" as const,createdAt:1,status:"ready" as const};
  it("keeps local unsent editing and refuses all server/native states",()=>{
    expect(canEditQueuedEntry(ready)).toBe(true);
    for(const status of ["deferred","pending","accepted","sending","unknown","delivered","failed"] as const){
      expect(canEditQueuedEntry({...ready,status,jobId:"server-job"})).toBe(false);
      expect(canEditQueuedEntry({...ready,status})).toBe(false);
    }
    expect(canEditQueuedEntry({...ready,jobId:"server-job"})).toBe(false);
    expect(canEditQueuedEntry({...ready,nativeTurnId:"already-admitted"})).toBe(false);
    expect(canEditQueuedEntry({...ready,mode:"steer"})).toBe(false);
  });
});
