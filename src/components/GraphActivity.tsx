import {
  createContext,
  memo,
  useCallback,
  useContext,
  useLayoutEffect,
  useImperativeHandle,
  useEffect,
  useRef,
  type Ref,
  useMemo,
  useState,
  useSyncExternalStore,
  type ComponentProps,
  type CSSProperties,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { formatRate } from '../traffic';
import { useTrafficDisplay } from '../trafficDisplay';
import { Handle } from '@xyflow/react';
import { activityPortKey, noGraphActivity, type GraphActivity } from '../graph/activity';
import useGraphActivity, { type GraphActivitySource } from '../useGraphActivity';
import { useLiveSnapshot } from '../useRuntime';

type DecorationKind = 'edges' | 'ports';
type Listener = () => void;

class ActivityStore {
  private activity = noGraphActivity;
  private readonly listeners = {
    edges: new Map<string, Set<Listener>>(),
    ports: new Map<string, Set<Listener>>(),
  };

  level(kind: DecorationKind, id: string) {
    return this.activity[kind].get(id) ?? 0;
  }

  subscribe(kind: DecorationKind, id: string, listener: Listener) {
    const subscriptions = this.listeners[kind];
    const listeners = subscriptions.get(id) ?? new Set<Listener>();
    listeners.add(listener);
    subscriptions.set(id, listeners);
    return () => {
      listeners.delete(listener);
      if (!listeners.size) subscriptions.delete(id);
    };
  }

  update(activity: GraphActivity) {
    const previous = this.activity;
    if (previous === activity) return;
    this.activity = activity;
    for (const kind of ['edges', 'ports'] as const) {
      const before = previous[kind],
        after = activity[kind];
      for (const [id, level] of before)
        if (level !== (after.get(id) ?? 0))
          this.listeners[kind].get(id)?.forEach((notify) => notify());
      for (const [id, level] of after)
        if (level !== 0 && !before.has(id))
          this.listeners[kind].get(id)?.forEach((notify) => notify());
    }
  }
}

const GraphActivityContext = createContext<ActivityStore | null>(null);
const idleLevel = () => undefined;
const noSubscription = () => {};

export function useGraphActivityLevel(kind: DecorationKind, id: string): number | undefined {
  const store = useContext(GraphActivityContext);
  const subscribe = useCallback(
    (listener: Listener) => store?.subscribe(kind, id, listener) ?? noSubscription,
    [store, kind, id],
  );
  return useSyncExternalStore(subscribe, () => store?.level(kind, id), idleLevel);
}

type PointerPosition = Pick<MouseEvent, 'clientX' | 'clientY'>;
export type LinkHover = {
  enter: (id: string, point: PointerPosition) => void;
  move: (point: PointerPosition) => void;
  leave: () => void;
};

/** Keep pointer motion out of React Flow and layout. Only the tooltip moves. */
function position(tip: HTMLDivElement, { clientX: x, clientY: y }: PointerPosition) {
  const dx = x > window.innerWidth - 220 ? 'calc(-100% - 14px)' : '14px';
  const dy = y > window.innerHeight - 86 ? 'calc(-100% - 16px)' : '16px';
  tip.style.transform = `translate(${x}px, ${y}px) translate(${dx}, ${dy})`;
}

/** Polling state belongs to the decorations, not the entire editor. */
export function GraphActivityProvider({
  children,
  hoverRef,
  ...source
}: GraphActivitySource & { children: ReactNode; hoverRef?: Ref<LinkHover> }) {
  const [hovered, setHovered] = useState<string | null>(null);
  const [inspecting, setInspecting] = useState(false);
  const point = useRef<PointerPosition>({ clientX: 0, clientY: 0 });
  const tip = useRef<HTMLDivElement>(null);
  useImperativeHandle(
    hoverRef,
    () => ({
      enter(id, { clientX, clientY }) {
        point.current = { clientX, clientY };
        setHovered(id);
      },
      move({ clientX, clientY }) {
        point.current = { clientX, clientY };
        if (tip.current) position(tip.current, point.current);
      },
      leave() {
        setHovered(null);
      },
    }),
    [],
  );
  useEffect(() => {
    if (!hovered) return;
    const clear = () => setHovered(null);
    if (!source.compilation || !source.graph.edges.some((edge) => edge.id === hovered)) {
      clear();
      return;
    }
    // With glow off, crossing a wire should not start a polling session.
    const delay = !source.enabled ? setTimeout(() => setInspecting(true), 180) : undefined;
    window.addEventListener('blur', clear);
    window.addEventListener('pointerdown', clear);
    document.addEventListener('visibilitychange', clear);
    return () => {
      clearTimeout(delay);
      setInspecting(false);
      window.removeEventListener('blur', clear);
      window.removeEventListener('pointerdown', clear);
      document.removeEventListener('visibilitychange', clear);
    };
  }, [hovered, source.graph.edges, source.compilation, source.enabled]);
  const { rate, glowMode } = useTrafficDisplay();
  const enabled = source.enabled || (hovered !== null && inspecting);
  const snapshot = useLiveSnapshot(source.runtime.snapshot, enabled);
  const activity = useGraphActivity({
    ...source,
    enabled,
    mode: glowMode,
    runtime: { ...source.runtime, snapshot },
  });
  const [store] = useState(() => new ActivityStore());
  useLayoutEffect(() => store.update(activity), [store, activity]);
  const show = !!hovered && activity.trafficEdges?.has(hovered);
  const rates = hovered ? activity.rates?.get(hovered) : null;
  useLayoutEffect(() => {
    if (tip.current) position(tip.current, point.current);
  }, [show, hovered]);
  return (
    <GraphActivityContext.Provider value={source.enabled ? store : null}>
      {children}
      {show &&
        createPortal(
          <div ref={tip} role="tooltip" className="link-rates">
            <span className="traffic-up">↑ Upload</span>
            <strong>
              {formatRate(activity.rates ? (rates?.uploadPerSecond ?? 0) : null, rate)}
            </strong>
            <span className="traffic-down">↓ Download</span>
            <strong>
              {formatRate(activity.rates ? (rates?.downloadPerSecond ?? 0) : null, rate)}
            </strong>
          </div>,
          document.body,
        )}
    </GraphActivityContext.Provider>
  );
}

// Only these small decorations subscribe to samples; cards and path layout do not.
export const ActivityHandle = memo(function ActivityHandle({
  nodeId,
  style,
  ...props
}: ComponentProps<typeof Handle> & { nodeId: string }) {
  const activity = useGraphActivityLevel(
    'ports',
    activityPortKey(nodeId, props.type, props.id ?? ''),
  );
  const glowStyle = useMemo(
    () =>
      activity === undefined ? style : ({ ...style, '--traffic-glow': activity } as CSSProperties),
    [style, activity],
  );
  return <Handle {...props} style={glowStyle} />;
});

export const EdgeActivity = memo(function EdgeActivity({
  id,
  path,
  color,
}: {
  id: string;
  path: string;
  color: CSSProperties['stroke'];
}) {
  const activity = useGraphActivityLevel('edges', id);
  if (activity === undefined) return null;
  return (
    <g
      className="edge-activity"
      style={{ opacity: activity }}
      fill="none"
      color={color}
      strokeLinecap="round"
      strokeLinejoin="round"
      pointerEvents="none"
      aria-hidden="true"
    >
      <path d={path} strokeWidth={18} strokeOpacity={0.14} />
      <path d={path} strokeWidth={10} strokeOpacity={0.32} />
      <path d={path} strokeWidth={4} strokeOpacity={0.85} stroke="var(--activity-core)" />
    </g>
  );
});
