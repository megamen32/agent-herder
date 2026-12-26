import {describe,it,expect} from 'vitest';
import {attachmentControls,attachmentsBlocked} from '../src/web-ui/composer-queue.js';
const target={hostId:'h',harness:'same-harness',sessionId:'s'};
const declared={target,instanceRef:'i',available:true,imageInput:true,fileInput:false};
describe('composer attachment delivery is selected-owner evidence',()=>{
  it('requires an exact verified session and explicit supported flags',()=>{
    const ok=attachmentControls(declared,target,true);
    expect(ok).toEqual({target,imageInput:true,fileInput:false});
    for(const evidence of [undefined,null,{}, {...declared,available:false},{...declared,instanceRef:''},{...declared,target:{...target,hostId:'other'}},{...declared,target:{...target,sessionId:'other'}}]){
      const denied=attachmentControls(evidence,target,true);
      expect(denied.imageInput).toBe(false);expect(denied.fileInput).toBe(false);
    }
    expect(attachmentControls(declared,target,false).imageInput).toBe(false);
    expect(attachmentControls({...declared,imageInput:'yes'},target,true).imageInput).toBe(false);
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
