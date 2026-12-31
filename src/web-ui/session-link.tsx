/** A session identity and verified route supplied by the backend. */
export type SessionLinkData = Readonly<{ label: string; url: string }>;

export function SessionLink({ link }: { link?: SessionLinkData | null }) {
  return link ? <a className="herder-session-link" href={link.url}><span className="herder-session-label">{link.label}</span></a> : null;
}
