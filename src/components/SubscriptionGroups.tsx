import { useLanguage } from '../language';
import { ownValue } from '@wayrill/core/xrayJson';
import { useDeferredValue, useMemo, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import type { StashGroup } from '../profiles/import';
import { DEFAULT_GROUP_ID } from '../profiles/stashModel';
import { maintenanceDefaults } from '../profiles/subscriptionState';
import type { MaintenanceStatus } from '../profiles/useSubscriptionMaintenance';
import type { RefreshProgress } from '../profiles/subscriptionManagement';
import ResultPager, { usePagedResults } from './ResultPager';
import ActionMenu from './ActionMenu';

export default function SubscriptionGroups({
  groups,
  busy,
  canDownload,
  canTest,
  statuses,
  progress,
  problems,
  onBrowse,
  onEdit,
  onRefresh,
  onRefreshAll,
  onPause,
  onExport,
  onFile,
  onRemove,
  onTest,
  onCancel,
  cancellableGroup,
}: {
  groups: StashGroup[];
  busy: boolean;
  canDownload: boolean;
  canTest: boolean;
  statuses: Record<string, MaintenanceStatus>;
  progress: RefreshProgress | null;
  problems: Record<string, string>;
  onBrowse: (group: StashGroup, availability?: string) => void;
  onEdit: (group: StashGroup, trigger: HTMLButtonElement) => void;
  onRefresh: (group: StashGroup) => void;
  onRefreshAll: () => void;
  onPause: (group: StashGroup) => void;
  onExport: (group: StashGroup) => void;
  onFile: (group: StashGroup) => void;
  onRemove: (group: StashGroup) => void;
  onTest: (group: StashGroup) => void;
  onCancel: (id: string) => void;
  cancellableGroup?: string;
}) {
  const interval = (minutes: number) =>
    minutes % 1440 === 0
      ? `${minutes / 1440} d`
      : minutes % 60 === 0
        ? `${minutes / 60} h`
        : `${minutes} min`;
  const { t } = useLanguage();
  const [query, setQuery] = useState('');
  const term = useDeferredValue(query.trim().toLocaleLowerCase());
  const filtered = useMemo(
    () =>
      groups.filter(
        (group) => group.id !== DEFAULT_GROUP_ID && group.name.toLocaleLowerCase().includes(term),
      ),
    [groups, term],
  );
  const summaries = useMemo(
    () =>
      new Map(
        groups.map((group) => {
          let locked = 0;
          for (const entry of group.entries) {
            if (entry.locked) locked++;
          }
          return [group.id, { locked }];
        }),
      ),
    [groups],
  );
  const { items, listRef, setPage, pager } = usePagedResults(filtered, 30);
  const time = (value: number | null) =>
    value ? new Date(value).toLocaleString() : 'Never refreshed';
  return (
    <section aria-label={t('Subscription groups')} className="subscription-groups">
      <div className="form-row subscription-group-tools">
        <label>
          {t('Find group')}
          <input
            className="text-control"
            aria-label={t('Find subscription group')}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setPage(0);
            }}
            autoComplete="off"
          />
        </label>
        <button
          className="secondary-button"
          disabled={busy || !canDownload || !groups.some((group) => group.url)}
          title="Refresh all URL groups, including paused groups"
          onClick={onRefreshAll}
        >
          <RefreshCw size={14} /> {t('Refresh all')}
        </button>
      </div>
      {progress && busy && (
        <p role="status">
          {progress.completed}/{progress.total} groups · {progress.active || 'Finishing…'}
        </p>
      )}
      <div ref={listRef} className="subscription-group-list" role="list">
        {items.map((group) => {
          const summary = summaries.get(group.id)!;
          const settings = group.maintenance ?? maintenanceDefaults;
          const status = ownValue(statuses, group.id);
          const running = status && ['testing', 'refreshing'].includes(status.state);
          return (
            <article key={group.id} role="listitem" className="subscription-group-row">
              <div className="subscription-group-summary">
                <button
                  className="subscription-group-name"
                  disabled={busy}
                  onClick={() => onBrowse(group)}
                >
                  <bdi>{group.name}</bdi>
                </button>
                <span>
                  {group.entries.length.toLocaleString()} entries
                  {summary.locked ? ` · ${summary.locked.toLocaleString()} locked` : ''}
                </span>
                <span>
                  {group.maintenancePaused
                    ? t('Automatic maintenance paused')
                    : [
                        group.url && settings.autoRefresh
                          ? `Refresh every ${interval(settings.refreshMinutes)}`
                          : t('Manual refresh'),
                        settings.removeUnreachable ? t('Remove unreachable after loading') : '',
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                  {' · '}
                  {group.url ? time(group.updatedAt) : t('File / pasted configurations')}
                </span>
                {(problems[group.id] || status?.state === 'error') && (
                  <span className="stash-problem" role="alert">
                    {problems[group.id] || status?.message}
                  </span>
                )}
                {running && <span role="status">{status.message}</span>}
              </div>
              <div className="action-row">
                <button
                  className="secondary-button"
                  disabled={busy}
                  onClick={(event) => onEdit(group, event.currentTarget)}
                >
                  {t('Settings…')}
                </button>
                <button
                  className="secondary-button"
                  disabled={busy || !canDownload || !group.url}
                  onClick={() => onRefresh(group)}
                >
                  <RefreshCw size={14} /> {t('Refresh')}
                </button>
                <ActionMenu
                  label={`More actions for ${group.name}`}
                  items={[
                    {
                      label: group.maintenancePaused
                        ? t('Resume automatic maintenance')
                        : t('Pause automatic maintenance'),
                      disabled: busy,
                      action: () => onPause(group),
                    },
                    {
                      label: t('Retest group'),
                      disabled: busy || !canTest || !group.entries.length,
                      action: () => onTest(group),
                    },
                    ...(cancellableGroup === group.id
                      ? [{ label: t('Cancel current run'), action: () => onCancel(group.id) }]
                      : []),
                    { label: t('Export group…'), disabled: busy, action: () => onExport(group) },
                    { label: t('Update from file…'), disabled: busy, action: () => onFile(group) },
                    { label: t('Remove group…'), disabled: busy, action: () => onRemove(group) },
                  ]}
                />
              </div>
            </article>
          );
        })}
      </div>
      {!filtered.length && (
        <p className="empty-state empty-state--centered">
          {groups.length > 1
            ? t('No matching groups.')
            : t('Add a subscription or import configurations to create a group.')}
        </p>
      )}
      <ResultPager
        {...pager}
        label="Subscription groups"
        disabled={busy || term !== query.trim().toLocaleLowerCase()}
      />
    </section>
  );
}
