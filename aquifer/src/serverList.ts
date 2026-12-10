import type { SavedSession, ServerStatus } from './remoteClient';

export interface ManagedServer {
  id: string;
  name: string;
  link: SavedSession;
  configPath: string;
}

const storageKey = 'wayrill.aquifer.servers.v1';

function validServer(value: unknown): value is ManagedServer {
  if (!value || typeof value !== 'object') return false;
  const { id, name, link, configPath } = value as ManagedServer;
  return (
    typeof id === 'string' &&
    !!id &&
    typeof name === 'string' &&
    !!name.trim() &&
    typeof configPath === 'string' &&
    configPathProblem(configPath) === '' &&
    !!link &&
    typeof link.id === 'string' &&
    !!link.id &&
    typeof link.name === 'string' &&
    typeof link.host === 'string' &&
    !!link.host &&
    typeof link.user === 'string' &&
    Number.isInteger(link.port) &&
    link.port > 0 &&
    link.port <= 65535
  );
}

export function loadServers(): ManagedServer[] {
  const value: unknown = JSON.parse(localStorage.getItem(storageKey) ?? '[]');
  if (
    !Array.isArray(value) ||
    !value.every(validServer) ||
    new Set(value.map(({ id }) => id)).size !== value.length
  )
    throw new Error('Could not read the saved server list.');
  return value;
}

export function saveServers(servers: ManagedServer[]) {
  if (!servers.every(validServer))
    throw new Error('Check the server name, SSH host and port, and configuration path.');
  try {
    localStorage.setItem(storageKey, JSON.stringify(servers));
  } catch {
    throw new Error('Could not save the server list.');
  }
}

export function configPathProblem(path: string): string {
  if (
    path &&
    (!path.startsWith('/') ||
      path.length > 4096 ||
      /[*?[\]"]/.test(path) ||
      Array.from(path).some((char) => {
        const code = char.charCodeAt(0);
        return code < 32 || (code >= 127 && code <= 159);
      }))
  )
    return 'Enter one absolute Linux file path without wildcards, quotes or control characters.';
  return '';
}

export function sessionAddress({ host, user, port }: SavedSession) {
  const address = host.includes(':') && !host.startsWith('[') ? `[${host}]` : host;
  return `${user ? `${user}@` : ''}${address}:${port}`;
}

export type ServerHealth = ReturnType<typeof serverHealth>;

export function serverHealth(status: ServerStatus) {
  return {
    checkedAt: status.checkedAt,
    reboot: status.reboot.required,
    restartXray: status.xray.processes.some((process) => process.replacedExecutable),
    reloadSystemd: [...status.xray.services, ...(status.nginxServices ?? [])].some(
      (service) => service.needsDaemonReload,
    ),
    updates: status.apt.error ? null : status.apt.upgraded,
    heldBack: status.apt.heldBack,
    aptAvailable: status.apt.available,
  };
}
