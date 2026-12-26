import {describe,it,expect,vi} from 'vitest';
import {attachmentControls,attachmentsBlocked,attachmentBudgetError,sameAttachmentOwner,planComposerAttachments,photoDimensions,uploadComposerAttachments,shrinkComposerPhoto} from '../src/web-ui/composer-queue.js';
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
  it('keeps fitting images, shrinks only supported JPEGs, and reserves existing/other file bytes',()=>{
    expect(planComposerAttachments(controls,[],[jpeg(M)],'image')).toEqual({kind:'ready',plan:[{action:'keep',maxBytes:M}]});
    expect(planComposerAttachments(controls,[M],[jpeg(5*M)],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:M}]});
    expect(planComposerAttachments(controls,[],[jpeg(5*M),{size:M,type:'image/png'}],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:M},{action:'keep',maxBytes:M}]});
    expect(planComposerAttachments(controls,[],[jpeg(5*M),jpeg(M/4)],'image')).toEqual({kind:'ready',plan:[{action:'shrink',maxBytes:7*M/4},{action:'keep',maxBytes:M/4}]});
    for(const [caps,prior,files,kind] of [
      [controls,[],[jpeg(5*M)],'file'],
      [{...controls,fileInput:true},[],[jpeg(5*M)],'file'],
      [{...controls,imageInput:false},[],[jpeg(M)],'image'],
      [controls,[],[{size:5*M,type:'image/png'}],'image'],
      [controls,[2*M],[jpeg(5*M)],'image'],
      [controls,Array(16).fill(1),[jpeg(5*M)],'image'],
      [controls,[-1],[jpeg(5*M)],'image'],
      [controls,[],[jpeg(32*M)],'image'],
    ] as const) expect(planComposerAttachments(caps,prior,files,kind).kind).toBe('refuse');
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
