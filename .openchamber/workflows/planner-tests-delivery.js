export const meta = {
  name: 'planner-tests-delivery',
  description: 'Research, planner-owned tests, implementation, deterministic checks, review, release and live acceptance',
  phases: ['Research', 'Plan and tests', 'Implement', 'Deterministic tests', 'Review', 'Merge and deploy', 'Live acceptance'],
  args: {
    outcome: { type: 'text', description: 'User-visible outcome and real acceptance surface', required: true },
    directory: { type: 'string', description: 'Absolute project checkout path', required: true }
  }
};

phase('Research');
const research = await agent(`Research only in ${args.directory}. Outcome:\n${args.outcome}\nTrace the real production path, identify the first failing transition, affected callers/config, cheapest exact RED, rollback and real acceptance. Do not edit.`, {
  id: 'research', label: 'Terra researches', phase: 'Research', model: 'opencodex/gpt-6.1-terra',
  schema: { type:'object', properties:{rootCause:{type:'string'},affected:{type:'array',items:{type:'string'}},red:{type:'string'},acceptance:{type:'string'},rollback:{type:'string'}}, required:['rootCause','affected','red','acceptance','rollback'] }
});
if (!research) return {status:'failed', phase:'Research'};

phase('Plan and tests');
const planned = await agent(`Work in a clean worktree off current main for ${args.directory}. Outcome:\n${args.outcome}\nResearch:\n${JSON.stringify(research)}\nWrite the smallest plan, then WRITE AND COMMIT independent failing regression/acceptance tests before implementation. Do not implement production code. Prove the tests fail for the intended reason. Return branch/worktree/test commit and exact deterministic commands.`, {
  id:'plan-tests', label:'Sol plans and writes tests', phase:'Plan and tests', model:'opencodex/gpt-6.2-sol',
  schema:{type:'object',properties:{plan:{type:'array',items:{type:'string'}},branch:{type:'string'},worktree:{type:'string'},testCommit:{type:'string'},testFiles:{type:'array',items:{type:'string'}},red:{type:'string'},commands:{type:'array',items:{type:'string'}},invariants:{type:'array',items:{type:'string'}}},required:['plan','branch','worktree','testCommit','testFiles','red','commands','invariants']}
});
if (!planned) return {status:'failed', phase:'Plan and tests'};

phase('Implement');
let implementation = await agent(`Implement ${args.outcome} in ${planned.worktree} on ${planned.branch}, starting from planner test commit ${planned.testCommit}. Plan/tests:\n${JSON.stringify(planned)}\nResearch:\n${JSON.stringify(research)}\nMake the smallest production change that turns the independent tests green. Do not weaken tests. Commit and push.`, {
  id:'implement', label:'Terra implements', phase:'Implement', model:'opencodex/gpt-6.1-terra',
  schema:{type:'object',properties:{commit:{type:'string'},branch:{type:'string'},worktree:{type:'string'},files:{type:'array',items:{type:'string'}},green:{type:'string'},commands:{type:'array',items:{type:'string'}}},required:['commit','branch','worktree','files','green','commands']}
});
if (!implementation) return {status:'failed', phase:'Implement'};

phase('Deterministic tests');
let tests = await agent(`Act only as a deterministic command runner. In ${implementation.worktree}, verify ${implementation.commit}, then run each unique command exactly and the repository-required non-AI checks. Commands: ${JSON.stringify([...planned.commands,...implementation.commands])}. Do not edit, review or waive failures.`, {
  id:'tests-1', label:'Run deterministic tests', phase:'Deterministic tests', model:'opencodex/gpt-6.1-terra',
  schema:{type:'object',properties:{pass:{type:'boolean'},commit:{type:'string'},runs:{type:'array',items:{type:'object',properties:{command:{type:'string'},exit:{type:'integer'},summary:{type:'string'}},required:['command','exit','summary']}},failures:{type:'array',items:{type:'string'}}},required:['pass','commit','runs','failures']}
});
if (!tests?.pass) {
  implementation = await agent(`Fix only these deterministic failures in the same branch/worktree without weakening planner tests: ${JSON.stringify(tests)}. Commit/push the correction.`, {
    id:'implement-fix', forkFrom:'implement', label:'Terra fixes failed checks', phase:'Implement', model:'opencodex/gpt-6.1-terra',
    schema:{type:'object',properties:{commit:{type:'string'},branch:{type:'string'},worktree:{type:'string'},files:{type:'array',items:{type:'string'}},green:{type:'string'},commands:{type:'array',items:{type:'string'}}},required:['commit','branch','worktree','files','green','commands']}
  });
  if (!implementation) return {status:'failed',phase:'Implement correction'};
  tests = await agent(`Deterministically rerun planner and project checks on ${implementation.commit} in ${implementation.worktree}. No edits or waivers. Commands: ${JSON.stringify([...planned.commands,...implementation.commands])}.`, {
    id:'tests-2', label:'Rerun deterministic tests', phase:'Deterministic tests', model:'opencodex/gpt-6.1-terra',
    schema:{type:'object',properties:{pass:{type:'boolean'},commit:{type:'string'},runs:{type:'array',items:{type:'object',properties:{command:{type:'string'},exit:{type:'integer'},summary:{type:'string'}},required:['command','exit','summary']}},failures:{type:'array',items:{type:'string'}}},required:['pass','commit','runs','failures']}
  });
}
if (!tests?.pass) return {status:'failed',phase:'Deterministic tests',planned,implementation,tests};

phase('Review');
const review = await agent(`Review implementation ${implementation.commit} against the plan and independent tests you authored. Inspect source/diff and test evidence. No edits. Reject on any HIGH issue or if the real acceptance path is not addressed. Plan/tests: ${JSON.stringify(planned)} Implementation: ${JSON.stringify(implementation)} Runs: ${JSON.stringify(tests)}`, {
  id:'review', forkFrom:'plan-tests', label:'Sol reviews against its tests', phase:'Review', model:'opencodex/gpt-6.2-sol',
  schema:{type:'object',properties:{approve:{type:'boolean'},findings:{type:'array',items:{type:'object',properties:{severity:{type:'string',enum:['HIGH','MEDIUM','LOW']},finding:{type:'string'}},required:['severity','finding']}},summary:{type:'string'}},required:['approve','findings','summary']}
});
if (!review?.approve) return {status:'failed',phase:'Review',planned,implementation,tests,review};

phase('Merge and deploy');
const deployment = await agent(`Own the release of ${implementation.commit} for ${args.outcome}. Work in ${implementation.worktree}. Reconcile current main and every accepted/UNKNOWN operation before retrying. Resolve conflicts without weakening tests, merge the reviewed change into main, push main, run the repository's canonical guarded deployment with rollback preserved, and read back the exact running commit/process. A PR, green CI, artifact or staging state is not completion. Do not ask the owner for reversible technical decisions.`, {
  id:'merge-deploy', forkFrom:'implement', label:'Sol merges and deploys', phase:'Merge and deploy', model:'opencodex/gpt-6.2-sol',
  schema:{type:'object',properties:{success:{type:'boolean'},mergeCommit:{type:'string'},runningCommit:{type:'string'},deploymentTarget:{type:'string'},rollback:{type:'string'},evidence:{type:'array',items:{type:'string'}},failure:{type:'string'}},required:['success','mergeCommit','runningCommit','deploymentTarget','rollback','evidence','failure']}
});
if (!deployment?.success) return {status:'failed',phase:'Merge and deploy',planned,implementation,tests,review,deployment};

phase('Live acceptance');
const acceptance = await agent(`Independently verify the real user surface for ${args.outcome}. Deployed commit: ${deployment.runningCommit}. Acceptance contract: ${research.acceptance}. Use the real browser/protocol/bash path, reconcile receipts and prove the user-visible result. Do not substitute tests/build/status for the outcome.`, {
  id:'accept', label:'Luna validates live result', phase:'Live acceptance', model:'opencodex/gpt-6-luna',
  schema:{type:'object',properties:{success:{type:'boolean'},evidence:{type:'array',items:{type:'string'}},failure:{type:'string'}},required:['success','evidence','failure']}
});
return {status:acceptance?.success?'accepted':'failed',planned,implementation,tests,review,deployment,acceptance};
