import type { FleetHost } from '../../mesh/fleet-contract.js';

type Build = { version: string; protocolVersion?: string; compatibility: string };
type VersionedHost = FleetHost & { builds?: Build[] };

const compatibilityLabel: Record<string, string> = {
  compatible: 'Совместим',
  update_local: 'Обновите Herder на этой машине',
  update_remote: 'Обновите Herder на удалённой машине',
  unknown: 'Совместимость не подтверждена',
};

export function FleetBuilds({ host }: { host: VersionedHost }) {
  if (!host.builds?.length) {
    return <span className="row-sub">Версия Herder не получена</span>;
  }
  return <>{host.builds.map(build => <span className="row-sub" key={build.version}>
    Herder <span title={build.version}>{build.version.replace(/\+([0-9a-f]{8})[0-9a-f]+$/, '+$1')}</span>
    {build.protocolVersion && ` · протокол ${build.protocolVersion}`}
    {' · '}{compatibilityLabel[build.compatibility] ?? compatibilityLabel.unknown}
  </span>)}</>;
}
