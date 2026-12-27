import type { UpdateDownloadPreference } from '../useUpdateDownloadPreference';

export default function UpdateDownloadOption({
  preference,
  disabled,
}: {
  preference: UpdateDownloadPreference;
  disabled?: boolean;
}) {
  return (
    <>
      <label className="check-control">
        <input
          type="checkbox"
          checked={preference.direct}
          disabled={disabled}
          onChange={(event) => preference.change(event.target.checked)}
        />
        Download updates directly
      </label>
      <p className="dialog-note">
        {preference.direct
          ? 'Check for updates and download through the Windows internet connection.'
          : 'Check for updates and download through the running Wayrill connection.'}
      </p>
      {preference.error && <p className="notice notice--error">{preference.error}</p>}
    </>
  );
}
