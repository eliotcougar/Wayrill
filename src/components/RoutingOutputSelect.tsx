import { newPresetOutput } from '../graph/routingPresets';
import type { NamedOutput } from '../graph/rules';

export default function RoutingOutputSelect({
  label,
  role,
  options,
  value,
  fixed,
  disabled,
  onChange,
}: {
  label: string;
  role: NamedOutput;
  options: { id: string; label: string }[];
  value: string;
  fixed?: boolean;
  disabled?: boolean;
  onChange: (id: string) => void;
}) {
  return (
    <select
      aria-label={label}
      value={value}
      disabled={disabled}
      onChange={(event) => onChange(event.currentTarget.value)}
    >
      {!value && (
        <option value="" disabled>
          {fixed ? 'Select an existing output' : 'Choose an output'}
        </option>
      )}
      {!fixed && !disabled && <option value={newPresetOutput}>New output · {role.name}</option>}
      {options.map((option) => (
        <option key={option.id} value={option.id}>
          {option.label}
        </option>
      ))}
    </select>
  );
}
