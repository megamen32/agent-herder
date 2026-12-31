//! The native answer stream belongs to the same detached worker as the turn.
//! Only one actor owns CLI stdin; typed IPC requests and native stdout are
//! handled sequentially, and no user form is answered by generic text.
use super::{ended, event, observe_frame, only_lost_jobs, Outcome};
use crate::adapters::claude::{
    native_questions::MAX_STREAM_FRAME,
    native_stream::{NativeStream, StreamEvent},
    owner_ipc::{ChildChannel, OwnerCommand},
};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read},
    path::Path,
    process::{Child, ChildStdout},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
const MAX_FRAME: u64 = MAX_STREAM_FRAME as u64;

pub(super) fn drive(
    mut child: Child, stdout: ChildStdout, channel: ChildChannel,
    prompt: String, session: &str, usage: &Path, stop: &Path,
) -> io::Result<Outcome> {
    let scope=channel.dispatcher_scope();
    let input=child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let (send, receive)=mpsc::sync_channel::<io::Result<Vec<u8>>>(8);
    // Bounded reader; the turn actor never blocks on a partial CLI frame.
    thread::spawn(move || {
        let mut reader=BufReader::new(stdout);
        loop {
            let mut line=Vec::new();
            match (&mut reader).take(MAX_FRAME+1).read_until(b'\n',&mut line) {
                Ok(0)=>break,
                Ok(n) if n as u64<=MAX_FRAME && line.last()==Some(&b'\n')=>{
                    if send.send(Ok(line)).is_err(){break;}
                }
                Ok(_)=>{let _=send.send(Err(io::ErrorKind::InvalidData.into()));break;}
                Err(error)=>{let _=send.send(Err(error));break;}
            }
        }
    });
    let outcome=(||->io::Result<Outcome>{
        let mut native=NativeStream::begin(scope.clone(),prompt,input)
            .map_err(|_|io::ErrorKind::InvalidData)?;
        let mut result=Outcome::Unknown;
        let mut exited_at=None;
        // A turn works on without its owner, as a herder restart replaces it.
        // Only an open form needs one: such a turn is cut and asks again.
        let mut owner=Some(channel);
        loop {
            if stop.exists(){return Ok(Outcome::Stopped);}
            let command=owner.as_mut().and_then(|channel|match channel.ready(){
                Ok(false)=>None,
                Ok(true)=>Some(channel.receive().ok().flatten()),
                Err(_)=>Some(None),
            });
            if let Some(command)=command {
                let submitted=match command {
                    Some(OwnerCommand::Answer{id,selections})=>{
                        let dispatch=native.answer(&scope,&id,&selections)
                            .map_err(|_|io::ErrorKind::InvalidData)?;
                        Some((id,dispatch))
                    }
                    Some(OwnerCommand::Decline{id})=>{
                        let dispatch=native.decline(&scope,&id)
                            .map_err(|_|io::ErrorKind::InvalidData)?;
                        Some((id,dispatch))
                    }
                    None=>None,
                };
                owner=owner.zip(submitted).and_then(|(mut channel,(id,dispatch))|
                    channel.submitted(&id,dispatch).ok().map(|_|channel));
            }
            if owner.is_none() && !native.pending().is_empty(){return Ok(Outcome::Cut);}
            if crate::process::child_exited_without_reap(child.id())? {
                let deadline=*exited_at.get_or_insert_with(||Instant::now()+Duration::from_secs(1));
                if Instant::now()>=deadline{return Ok(Outcome::Unknown);}
            }
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(line))=>{
                    let value:Value=serde_json::from_slice(&line).map_err(|_|io::ErrorKind::InvalidData)?;
                    match native.receive(&line).map_err(|_|io::ErrorKind::InvalidData)? {
                        StreamEvent::Question(event)=>match owner.as_mut().map(|channel|channel.publish(event)) {
                            Some(Err(error)) if error.kind()==io::ErrorKind::InvalidData=>return Err(error),
                            Some(Err(_))=>owner=None,
                            _=>{},
                        },
                        _=>{},
                    }
                    let text=std::str::from_utf8(&line).map_err(|_|io::ErrorKind::InvalidData)?;
                    observe_frame(text,&value,session,usage);
                    result=event(result,&value,session);
                    // A matching terminal frame is the existing turn
                    // completion witness. Question resolution itself only
                    // comes from the native typed tool-use receipt.
                    if value["type"]=="result" && value["session_id"].as_str().is_none_or(|s|s==session)
                        && !only_lost_jobs(&result,&value){
                        native.close();
                        // Preserve the old process-exit witness, not merely a
                        // terminal frame. No result from killed/failed child.
                        // Its exit hooks may take a while on a busy machine.
                        let deadline=Instant::now()+Duration::from_secs(60);
                        while !crate::process::child_exited_without_reap(child.id())? {
                            if stop.exists(){return Ok(Outcome::Stopped);}
                            if Instant::now()>=deadline{return Ok(Outcome::Unknown);}
                            thread::sleep(Duration::from_millis(20));
                        }
                        return Ok(result);
                    }
                }
                Ok(Err(error))=>return Err(error),
                Err(mpsc::RecvTimeoutError::Disconnected)=>{
                    // The pipe closes just before the process is gone.
                    let deadline=Instant::now()+Duration::from_secs(1);
                    while !crate::process::child_exited_without_reap(child.id())? && Instant::now()<deadline {
                        thread::sleep(Duration::from_millis(20));
                    }
                    return Ok(result);
                }
                Err(mpsc::RecvTimeoutError::Timeout)=>{},
            }
        }
    })();
    // Same process-group containment as the legacy worker. Always reap the
    // owned native process, even on IPC/frame failure; no global PID lookup.
    // How it ended says something only when it ended before our own kill.
    let by_itself=crate::process::child_exited_without_reap(child.id()).unwrap_or(false);
    unsafe { libc::kill(-(child.id() as i32),libc::SIGKILL); }
    let status=child.wait()?;
    outcome.map(|result| match result {
        Outcome::Unknown|Outcome::Answer(_) if by_itself=>ended(result,status),
        Outcome::Answer(_)=>Outcome::Unknown,
        result=>result,
    })
}
