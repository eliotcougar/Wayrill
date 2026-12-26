import { requireRecords } from '../graph/xrayJson';
import { prepareTestPlan, type TestPlanInput } from '../outboundTestPlan';

interface Fragment {
  value: unknown;
  index?: number;
}

// Share DNS context and dialer outbounds across probes as they are prepared.
// Assign wire indices only to fragments referenced by accepted targets.
export function compactTestPlan(input: TestPlanInput) {
  const byContent = new Map<string, Fragment>();
  const byReference = new WeakMap<object, Fragment>();
  function intern(value: unknown): Fragment {
    const object = typeof value === 'object' && value !== null ? value : undefined;
    const previous = object && byReference.get(object);
    if (previous) return previous;
    const key = JSON.stringify(value);
    const fragment = byContent.get(key) ?? { value };
    byContent.set(key, fragment);
    if (object) byReference.set(object, fragment);
    return fragment;
  }

  const { plan, targets } = prepareTestPlan(input, ({ id, outboundTag, config }) => {
    const { outbounds, ...fields } = config;
    return {
      id,
      outboundTag,
      outbounds: requireRecords(outbounds).map(intern),
      fields: Object.entries(fields).map(([key, value]) => [key, intern(value)] as const),
    };
  });

  const fragments: unknown[] = [];
  function index(fragment: Fragment) {
    return (fragment.index ??= fragments.push(fragment.value) - 1);
  }
  const preparedTargets = targets.map(({ id, outboundTag, outbounds, fields }) => ({
    id,
    outboundTag,
    outbounds: outbounds.map(index),
    fields: Object.fromEntries(fields.map(([key, value]) => [key, index(value)])),
  }));
  return { plan, preparedTargets, fragments };
}
