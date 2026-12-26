import { createProtocolFields } from '@wayrill/core/protocolFields';
import { protocolSource } from '@wayrill/core/protocolSource';

export type ProtocolField = import('@wayrill/core/protocolFields').ProtocolField<
  keyof typeof protocolSource
>;
export const { fieldsForStructure, settingsFields, structureProblems } =
  createProtocolFields(protocolSource);
