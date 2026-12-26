import {describe,it,expect} from 'vitest';
import {attachmentControls,attachmentsBlocked,attachmentBudgetError,sameAttachmentOwner} from '../src/web-ui/composer-queue.js';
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
