export const privateForwardingFormat = 'wayrill.private-forward';
export const privateForwardingPrefix = 'wr-private-';
export const maxPrivateServices = 32;
export const privateServiceDomain = (id: string) => `${id}.invalid`;
export const privateServicePort = 443;
export const privateId = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;

export type PrivateRelay = {
  address: string;
  port: number;
  serverName: string;
  security: 'tls' | 'reality';
  network: 'raw' | 'ws' | 'xhttp';
  publicKey?: string;
  shortId?: string;
  alpn?: ('h2' | 'http/1.1' | 'h3')[];
  path?: string;
  host?: string;
  mode?: 'auto' | 'packet-up' | 'stream-up' | 'stream-one';
};

export type PrivateService = { id: string; name: string; localPort: number };

export function isPrivateForwardingAccount(account: Record<string, unknown>) {
  return (
    account.reverse != null ||
    (typeof account.email === 'string' &&
      account.email.toLowerCase().startsWith(privateForwardingPrefix))
  );
}

export type PrivateForwardingProfile = {
  format: typeof privateForwardingFormat;
  version: 1;
  id: string;
  name: string;
  role: 'host' | 'viewer';
  relay: PrivateRelay;
  credential: string;
  services: PrivateService[];
};
