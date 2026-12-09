import { useState } from 'react';
import {
  defaultTestSettings,
  type OutboundTestSettings as TestSettings,
} from '../outboundTestSettings';
import {
  testUrlSuggestions,
  countryUrlSuggestions,
  speedUrlSuggestions,
  udpUrlSuggestions,
} from '../testUrlSuggestions';
import EditableSelect from './EditableSelect';

export default function OutboundTestSettings({
  draft,
  changed,
  onChange,
  onSave,
}: {
  draft: TestSettings;
  changed: boolean;
  onChange: (draft: TestSettings) => void;
  onSave: (draft: TestSettings) => void;
}) {
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  function edit(next: TestSettings) {
    setError('');
    setSaved(false);
    onChange(next);
  }
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!changed) return;
        try {
          onSave(draft);
          setError('');
          setSaved(true);
        } catch (error) {
          setError(error instanceof Error ? error.message : String(error));
        }
      }}
    >
      <div className="editor-field">
        <label htmlFor="outbound-test-url">Latency test URL</label>
        <EditableSelect
          id="outbound-test-url"
          label="Latency test URL"
          options={testUrlSuggestions}
          type="url"
          required
          value={draft.testUrl}
          onChange={(testUrl) => edit({ ...draft, testUrl })}
        />
        <p className="field-help">
          Use a small 2xx response from an endpoint that keeps the connection open.
        </p>
      </div>
      <div className="editor-field">
        <label className="check-control">
          <input
            type="checkbox"
            checked={draft.udpEnabled}
            onChange={(event) => edit({ ...draft, udpEnabled: event.target.checked })}
          />
          Test UDP with delay tests
        </label>
        <label htmlFor="outbound-udp-url">UDP test destination</label>
        <EditableSelect
          id="outbound-udp-url"
          label="UDP test destination"
          options={udpUrlSuggestions}
          value={draft.udpUrl}
          required={draft.udpEnabled}
          disabled={!draft.udpEnabled}
          onChange={(udpUrl) => edit({ ...draft, udpUrl })}
        />
        <p className="field-help">
          STUN checks UDP connectivity. DNS checks UDP to that resolver only.
        </p>
      </div>
      <div className="editor-field">
        <label htmlFor="outbound-country-url">Country / exit IP URL</label>
        <EditableSelect
          id="outbound-country-url"
          label="Country / exit IP URL"
          options={countryUrlSuggestions}
          type="url"
          value={draft.countryUrl}
          placeholder="Disabled when blank"
          onChange={(countryUrl) => edit({ ...draft, countryUrl })}
        />
      </div>
      <div className="editor-field">
        <label htmlFor="outbound-speed-url">Speed test URL</label>
        <EditableSelect
          id="outbound-speed-url"
          label="Speed test URL"
          options={speedUrlSuggestions}
          type="url"
          required
          value={draft.speedUrl}
          onChange={(speedUrl) => edit({ ...draft, speedUrl })}
        />
        <p className="field-help">
          Speed tests download for up to 5 seconds or 256 MiB per route. Use a download file URL.
        </p>
      </div>
      {error && (
        <p role="alert" className="notice notice--error">
          {error}
        </p>
      )}
      <div className="action-row">
        <button
          type="button"
          className="secondary-button"
          onClick={() => edit(defaultTestSettings)}
        >
          Reset test defaults
        </button>
        <button type="submit" className="primary-button" disabled={!changed}>
          Save test settings
        </button>
        {saved && (
          <span role="status" className="field-help">
            Test settings saved.
          </span>
        )}
      </div>
    </form>
  );
}
