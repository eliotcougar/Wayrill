import { Activity, CircleCheck, CircleHelp, RefreshCw, TriangleAlert, Wrench } from 'lucide-react';
import { useEffect, useState } from 'react';
import useSharingHealth, { sampleSeconds, type Health } from '../useSharingHealth';

function advice(h: Health) {
  if (!h.guard)
    return 'Traffic protection could not be verified. Repair sharing before using shared devices.';
  if (!h.lan.connected) return 'Check the network cable or Wi-Fi bridge on the shared adapter.';
  if (!h.tunnel.connected) return 'ICS TUN is disconnected. Check routing status on this PC.';
  if (h.routeOnly)
    return 'The ICS TUN route is missing. It can be restored without disconnecting the LAN.';
  if (!h.route || !h.lan.forwarding || !h.tunnel.forwarding)
    return 'IPv4 forwarding is incomplete. Repair sharing to restore the tunnel path.';
  if (h.gateway === false)
    return 'The LAN gateway is unavailable. Check the sharing settings for this adapter.';
  if (h.dhcp === false)
    return 'Windows sharing is not listening for DHCP. Devices may be unable to get an IP address.';
  if (h.dns === false)
    return 'The Windows sharing DNS listener is missing. Devices using automatic DNS may be offline.';
  if (!h.gateway || !h.dhcp || !h.dns)
    return 'Some Windows sharing checks are unavailable. Refresh to try again.';
  return null;
}

function Check({
  label,
  value,
  ok,
  failed,
}: {
  label: string;
  value: boolean | null;
  ok: string;
  failed: string;
}) {
  const Icon = value === null ? CircleHelp : value ? CircleCheck : TriangleAlert;
  return (
    <span className="sharing-check" data-ok={value}>
      <Icon size={14} aria-hidden />
      {label} {value === null ? 'unknown' : value ? ok : failed}
    </span>
  );
}

function Countdown({ started }: { started: number }) {
  const [seconds, setSeconds] = useState(sampleSeconds);
  useEffect(() => {
    const timer = window.setInterval(() => {
      setSeconds(Math.max(0, sampleSeconds - Math.floor((performance.now() - started) / 1000)));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [started]);
  return <span aria-hidden>{seconds ? `${seconds} s remaining` : 'Reading counters…'}</span>;
}

export default function SharingHealth({ disabled }: { disabled: boolean }) {
  const { state, toggle, refresh, start, cancel, repair } = useSharingHealth();
  const { phase } = state;
  const health = 'health' in state ? state.health : undefined;
  const sample = 'sample' in state ? state.sample : undefined;
  const issue = health && advice(health);

  return (
    <details className="disclosure" onToggle={(event) => toggle(event.currentTarget.open)}>
      <summary>
        Internet sharing diagnostics
        {(phase === 'repairing' || phase === 'verifying') && <small>Repair in progress…</small>}
      </summary>
      <div className="sharing-health">
        {health && (
          <>
            <div className="sharing-links">
              {(['lan', 'tunnel'] as const).map((key) => {
                const link = health[key];
                const count = sample?.[key];
                return (
                  <div key={key} className="editor-panel editor-panel--subtle">
                    <strong>
                      {key === 'lan' ? 'LAN' : 'ICS TUN'} · {link.name}
                    </strong>
                    <div className="sharing-checks">
                      <Check label="Link" value={link.connected} ok="up" failed="down" />
                      <Check label="IPv4 forwarding" value={link.forwarding} ok="on" failed="off" />
                    </div>
                    {count && (
                      <span>
                        Unicast packets · {count.incoming.toLocaleString()} received ·{' '}
                        {count.outgoing.toLocaleString()} sent
                      </span>
                    )}
                  </div>
                );
              })}
            </div>
            <div className="sharing-checks">
              <Check label="Protection" value={health.guard} ok="verified" failed="unverified" />
              <Check label="IPv4 route" value={health.route} ok="present" failed="missing" />
              <Check label="Gateway" value={health.gateway} ok="192.168.137.1" failed="missing" />
              <div className="sharing-checks">
                <Check label="DHCP" value={health.dhcp} ok="listening" failed="missing" />
                <Check label="DNS" value={health.dns} ok="listening" failed="missing" />
              </div>
            </div>
          </>
        )}
        {state.phase === 'failed' && (
          <div role="alert" className="notice notice--error">
            {state.error}
          </div>
        )}
        <div role="status">
          {(phase === 'reading' || phase === 'starting') && 'Checking Internet sharing…'}
          {state.phase === 'repairing' &&
            (state.routeOnly ? 'Restoring the IPv4 route…' : 'Reconnecting the LAN to ICS TUN…')}
          {phase === 'verifying' && 'Waiting for the Windows gateway, DHCP and DNS…'}
          {phase === 'sampling' && 'Open a website or app on the shared device now.'}
          {state.phase === 'confirm' &&
            (state.health.routeOnly ? (
              <>
                Restore the missing IPv4 route on <strong>{state.health.tunnel.name}</strong>?
                Windows sharing will stay connected.
              </>
            ) : (
              <>
                Reconnect <strong>{state.health.lan.name}</strong> to{' '}
                <strong>{state.health.tunnel.name}</strong>? Shared devices will briefly lose their
                connection.
              </>
            ))}
          {state.phase === 'ready' && (
            <>
              {issue && (
                <div className="notice notice--warning">
                  {state.repaired && <strong>Repair needs attention. </strong>}
                  {issue}
                </div>
              )}
              {state.repaired &&
                !issue &&
                (state.repaired === 'route'
                  ? 'IPv4 route restored. Try the shared device again.'
                  : 'Sharing checks passed. Reconnect devices without an IP address and test their connection.')}
              {sample && <div>{sample.message}</div>}
            </>
          )}
        </div>
        {state.phase === 'ready' && (
          <div className="action-row sharing-actions">
            <button
              type="button"
              className="secondary-button"
              disabled={disabled}
              onClick={() => start('traffic')}
            >
              <Activity size={15} />
              Check traffic
            </button>
            <button
              type="button"
              className="secondary-button"
              disabled={disabled}
              onClick={refresh}
            >
              <RefreshCw size={15} />
              Refresh checks
            </button>
            <button
              type="button"
              className="secondary-button"
              disabled={disabled}
              onClick={() => start('repair')}
            >
              <Wrench size={15} />
              {state.health.routeOnly ? 'Restore IPv4 route…' : 'Repair Internet sharing…'}
            </button>
          </div>
        )}
        {state.phase === 'failed' && (
          <div className="action-row">
            <button
              type="button"
              className="secondary-button"
              disabled={disabled}
              onClick={refresh}
            >
              Recheck status
            </button>
          </div>
        )}
        {(state.phase === 'confirm' ||
          state.phase === 'starting' ||
          state.phase === 'sampling') && (
          <div className="action-row">
            {state.phase === 'sampling' && <Countdown started={state.started} />}
            <button type="button" className="secondary-button" onClick={cancel}>
              {state.phase === 'confirm' ? 'Cancel repair' : 'Cancel check'}
            </button>
            {state.phase === 'confirm' && (
              <button
                type="button"
                className="primary-button"
                disabled={disabled}
                onClick={() => void repair()}
              >
                {state.health.routeOnly ? 'Restore route' : 'Repair now'}
              </button>
            )}
          </div>
        )}
      </div>
    </details>
  );
}
