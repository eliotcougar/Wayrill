import type { NativeProjection, XrayGraphMetadata } from '@wayrill/core/nativeProjection';
export type { NativeProjection, XrayGraphMetadata } from '@wayrill/core/nativeProjection';
import type { Edge, Node, Viewport } from '@xyflow/react';

import type { ProtocolInboundKind, ProtocolOutboundKind } from '@wayrill/core/protocolCatalog';
export type { ProtocolInboundKind, ProtocolOutboundKind } from '@wayrill/core/protocolCatalog';
import type { SettingValue, SettingDefinition, SettingSection } from '@wayrill/core/settings';
export type { SettingValue, SettingDefinition, SettingSection } from '@wayrill/core/settings';

export type NodeKind =
  | ProtocolInboundKind
  | ProtocolOutboundKind
  | 'proxy-inbound'
  | 'inbound-placeholder'
  | 'xray-inbound'
  | 'xray-outbound'
  | 'xray-options'
  | 'xray-dns'
  | 'xray-dns-servers'
  | 'policy-group'
  | 'proxy-chain'
  | 'observatory'
  | 'routing-filter'
  | 'dns-handler'
  | 'dns-routing-filter'
  | 'dns-servers'
  | 'fakedns'
  | 'vless-outbound'
  | 'socks-outbound'
  | 'direct-outbound'
  | 'block-outbound';
export interface StashLink {
  groupId: string;
  entryId: string;
}
export type RuleNodeData = {
  /** Canvas-only inbound activation. Omitted means enabled; never an Xray field. */
  enabled?: boolean;
  stashLink?: StashLink;
  /** Pool editor marker. The configured outbound is the subscriber's default. */
  poolOutbound?: true;
  kind: NodeKind;
  label: string;
  description: string;
  settings: Record<string, SettingValue>;
  overrides?: string[];
  /** Derived core inheritance; excluded from saved graph documents. */
  coreDefaults?: string[];
  native?: NativeProjection;
  /** Compiler-only source tags for weights after nested outbound expansion. */
  preparedWeightTags?: Record<string, string>;
};
export type RuleNode = Node<RuleNodeData, 'rule'>;
export type RuleEdge = Edge;
export interface GlobalDefaults {
  localPoolSettings?: import('./poolSettings').PoolSettingKey[];
  resources?: import('./resources').ResourceSet;
  version: 1;
  settings: Record<string, SettingValue>;
}
export type PoolGraphLink = { id: string; target?: string };
interface GraphContent {
  /** Identifies the enrollment that supplied the managed routing graph. */
  poolId?: string;
  /** Published settings for this revision. Local defaults remain editable and intact. */
  poolSettings?: import('./poolSettings').PoolSettings;
  /** Subscriber-only bindings. A publication never supplies these values. */
  poolApplicationBindings?: import('./applications').PoolApplicationBindings;
  /** Local discovery results, replaced on recheck. Explicit choices take precedence. */
  poolAutomaticApplications?: import('./applications').PoolApplicationBindings;
  /** Filters reachable from the Pool template's TUN placeholder, even in Proxy mode. */
  poolTunFilters?: string[];
  /** Workspace quick-switch target; never an Xray setting. */
  mainOutboundId?: string;
  name: string;
  viewport?: Viewport;
  defaults?: GlobalDefaults;
  xray?: XrayGraphMetadata;
}
export interface GraphState extends GraphContent {
  /** Pool editor history only. The Pool stores these links beside its graph document. */
  poolLayerLinks?: PoolGraphLink[];
  nodes: RuleNode[];
  edges: RuleEdge[];
}

/** Only portable state goes on the wire. Canvas selection and compiler hints stay local. */
export interface GraphDocument extends GraphContent {
  nodes: (Pick<RuleNode, 'id' | 'type' | 'position'> & {
    data: Pick<
      RuleNodeData,
      | 'kind'
      | 'label'
      | 'description'
      | 'settings'
      | 'enabled'
      | 'overrides'
      | 'native'
      | 'stashLink'
      | 'poolOutbound'
    >;
  })[];
  edges: Pick<RuleEdge, 'id' | 'source' | 'target' | 'sourceHandle' | 'targetHandle'>[];
  format: 'wayrill.graph';
  version: 2;
}
export interface NodeDefinition {
  kind: NodeKind;
  title: string;
  group: 'Local capture' | 'Inbounds' | 'Rules & filters' | 'Outbounds';
  category: 'inbound' | 'filter' | 'rule' | 'outbound';
  summary: string;
  defaults: Record<string, SettingValue>;
  fields: SettingDefinition[];
  sections?: SettingSection[];
}
export type { Diagnostic } from '@wayrill/core/graphDiagnostics';
