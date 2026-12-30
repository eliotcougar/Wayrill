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
import { EdgeRoutesContext } from '@wayrill/ui/schematic/SchematicEdge';
import { wireSections, type Point } from '@wayrill/ui/schematic/edgePaths';
import { activityPortKey, type GraphActivity } from '../graph/activity';
import useGraphActivity, { type GraphActivitySource } from '../useGraphActivity';
import { useLiveSnapshot } from '../useRuntime';

type DecorationKind = 'edges' | 'ports';
type Listener = () => void;

class ActivityStore {
  private readonly levels = { edges: new Map<string, number>(), ports: new Map<string, number>() };
  private readonly listeners = {
    edges: new Map<string, Set<Listener>>(),
    ports: new Map<string, Set<Listener>>(),
  };

  level(kind: DecorationKind, id: string) {
    return this.levels[kind].get(id) ?? 0;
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
    for (const kind of ['edges', 'ports'] as const) {
      const displayed = this.levels[kind];
      const next = activity[kind];
      for (const id of displayed.keys()) {
        if (next.has(id)) continue;
        displayed.delete(id);
        this.listeners[kind].get(id)?.forEach((notify) => notify());
      }
      for (const [id, level] of next) {
        // Ignore small fluctuations that would continually restart a CSS
        // fade. Compare with the last painted level so gradual changes add
        // up. First activity, stops and the exact tooltip rates are immediate.
        const previous = displayed.get(id);
        if (previous !== undefined && Math.abs(previous - level) < 1 / 64) continue;
        displayed.set(id, level);
        this.listeners[kind].get(id)?.forEach((notify) => notify());
      }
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
  toGraph,
  ...source
}: GraphActivitySource & {
  children: ReactNode;
  hoverRef?: Ref<LinkHover>;
  toGraph?: (position: Point, options: { snapToGrid: false }) => Point;
}) {
  const [hovered, setHovered] = useState<string | null>(null);
  const [inspecting, setInspecting] = useState(false);
  const point = useRef<PointerPosition>({ clientX: 0, clientY: 0 });
  const tip = useRef<HTMLDivElement>(null);
  const paths = useContext(EdgeRoutesContext);
  const sections = useMemo(
    () => (hovered && toGraph ? wireSections(hovered, source.graph.edges, paths) : undefined),
    [hovered, source.graph.edges, paths, toGraph],
  );
  const [section, setSection] = useState<readonly string[]>();
  const updateSection = useCallback(() => {
    const { clientX: x, clientY: y } = point.current;
    const next =
      sections && toGraph ? sections(toGraph({ x, y }, { snapToGrid: false })) : undefined;
    if (next !== section) setSection(next);
  }, [sections, toGraph, section]);
  useLayoutEffect(updateSection, [updateSection]);
  useImperativeHandle(
    hoverRef,
    () => ({
      enter(id, { clientX, clientY }) {
        point.current = { clientX, clientY };
        setHovered(id);
      },
      move({ clientX, clientY }) {
        point.current = { clientX, clientY };
        updateSection();
        if (tip.current) position(tip.current, point.current);
      },
      leave() {
        setHovered(null);
      },
    }),
    [updateSection],
  );
  const overLink = hovered !== null;
  const valid = useMemo(
    () =>
      !!source.compilation &&
      hovered !== null &&
      source.graph.edges.some((edge) => edge.id === hovered),
    [hovered, source.graph.edges, source.compilation],
  );
  useEffect(() => {
    if (!overLink) return;
    const clear = () => setHovered(null);
    if (!valid) {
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
  }, [overLink, valid, source.enabled]);
  const { rate, glowMode } = useTrafficDisplay();
  const enabled = source.enabled || (valid && inspecting);
  const snapshot = useLiveSnapshot(source.runtime.snapshot, source.enabled);
  const activity = useGraphActivity({
    ...source,
    enabled,
    mode: source.enabled ? glowMode : 'hover',
    runtime: { ...source.runtime, snapshot },
  });
  const [store] = useState(() => new ActivityStore());
  useLayoutEffect(() => store.update(activity), [store, activity]);
  const totals = useMemo(() => {
    if (!hovered || !activity.trafficEdges) return;
    const ids = section ?? [hovered];
    let upload = 0,
      download = 0,
      links = 0;
    for (const id of ids) {
      if (!activity.trafficEdges.has(id)) continue;
      links++;
      const rate = activity.rates?.get(id);
      if (rate) {
        upload += rate.uploadPerSecond;
        download += rate.downloadPerSecond;
      }
    }
    if (!links) return;
    return {
      links,
      upload: activity.rates ? upload : null,
      download: activity.rates ? download : null,
    };
  }, [hovered, section, activity]);
  useLayoutEffect(() => {
    if (tip.current) position(tip.current, point.current);
  }, [totals]);
  return (
    <GraphActivityContext.Provider value={source.enabled ? store : null}>
      {children}
      {totals &&
        createPortal(
          <div ref={tip} role="tooltip" className="link-rates">
            {totals.links > 1 && <span className="link-total">Total · {totals.links} links</span>}
            <span className="traffic-up">↑ Upload</span>
            <strong>{formatRate(totals.upload, rate)}</strong>
            <span className="traffic-down">↓ Download</span>
            <strong>{formatRate(totals.download, rate)}</strong>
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
