// Unmerged branches of repositories on this host: every local and remote-tracking branch whose tip
// is not an ancestor of main, with its age, its commits outside main and how many of them already
// exist there (what a squash merge leaves behind).
// args: { repos: Array<{ path: string; main?: string }> } — main defaults to "main".
// Reads only. A path that is not a repository, or a missing branch, fails the run with the reason.
export default async function main(
  args: { repos: Array<{ path: string; main?: string }> } = { repos: [] },
) {
  const repositories: GitBranches[] = [];
  for (const repo of args.repos) {
    const report = await git({ op: "branches", path: repo.path, main: repo.main ?? "main" });
    repositories.push(report);
  }
  return { repositories, summary: repositories.map((report) => report.summary) };
}
