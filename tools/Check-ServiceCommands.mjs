import { readFileSync, writeFileSync } from 'node:fs';
import { strict as assert } from 'node:assert';
import { format, resolveConfig } from 'prettier';

const read = (path) => readFileSync(path, 'utf8').replaceAll('\r', '');
const commands = read('service/protocol/src/command.rs')
  .split('commands! {')[1]
  .split('}')[0]
  .trim()
  .split('\n')
  .map((row) => {
    const [, name, kind, delivery, client] =
      /^\s*"([\w.]+)" => (\w+), (Query|Once|Routing|Diagnostic), (Desktop|Bridge|Companion|Installer);$/.exec(
        row,
      ) ?? [];
    assert(name, 'Invalid command entry ' + row);
    return { name, kind, delivery, client };
  });
const methods = new Set(commands.map((c) => c.name));
assert.equal(methods.size, commands.length, 'Duplicate command');
// Catch a new dispatch arm even if it has no desktop caller yet.
for (const file of [
  'main',
  'kernel',
  'resources',
  'private_forwarding',
  'outbound_tests',
  'subscriptions',
]) {
  const source = read('service/daemon/src/' + file + '.rs').split('#[cfg(test)]\nmod tests')[0];
  // Leave the next opening quote intact in arms like "a.get" | "b.get" => ...
  for (const [, name] of source.matchAll(/"(\w+(?:\.\w+)+)"(?=\s*(?:=>|\|\s*"))/g)) {
    if (!/\.(dat|json)$/.test(name)) assert(methods.has(name), 'Unregistered dispatch arm ' + name);
  }
}
const defs = JSON.parse(read('service/api.schema.json')).$defs;
const routing = commands.filter((c) => c.delivery === 'Routing').map((c) => c.name);
assert.deepEqual(routing, [...defs.routingMethod.enum].sort());
assert.deepEqual(
  commands.filter((c) => c.delivery === 'Diagnostic').map((c) => c.name),
  ['routing.diagnosticStart'],
);

// Fail closed when a migrated request starts using a new schema construct.
const references = {
  routingMethod: 'RoutingMethod',
  routingTicket: 'string',
  resourceScheduleVersion: 'ResourceScheduleVersion',
  capturePlan: 'CapturePlan',
  displayNames: 'DisplayNames',
  resourcePlan: 'ResourceFilePlan',
};
function typeOf(field) {
  if (field.$ref) {
    const type = references[field.$ref.split('/').at(-1)];
    assert(type, field.$ref);
    return type;
  }
  if (field.enum) return field.enum.map((value) => JSON.stringify(value)).join(' | ');
  if (field.oneOf) return field.oneOf.map(typeOf).join(' | ');
  switch (field.type) {
    case 'boolean':
    case 'string':
    case 'null':
      return field.type;
    case 'integer':
      return 'number';
    case 'array':
      return 'Array<' + typeOf(field.items) + '>';
    case 'object': {
      if (!field.properties || Object.keys(field.properties).length === 0)
        return field.additionalProperties === false
          ? 'Record<string, never>'
          : 'Record<string, unknown>';
      assert.equal(field.additionalProperties, false);
      return (
        '{' +
        Object.entries(field.properties)
          .map(
            ([name, value]) =>
              name + (field.required?.includes(name) ? '' : '?') + ':' + typeOf(value),
          )
          .join(';') +
        '}'
      );
    }
    default:
      throw new Error('Missing wire type ' + JSON.stringify(field));
  }
}
const contracts = new Map();
function register(request) {
  if (request.$ref) return register(defs[request.$ref.split('/').at(-1)]);
  if (request.oneOf) return request.oneOf.forEach(register);
  const { method, params } = request.properties;
  for (const name of method.enum ?? [method.const]) {
    assert(methods.has(name), 'Unregistered method ' + name);
    if (request['x-result']) {
      assert(!contracts.has(name), 'Duplicate typed request ' + name);
      contracts.set(name, '[' + typeOf(params) + ', ' + request['x-result'] + ']');
    }
  }
}
register(defs.request);
for (const { name, kind } of commands) {
  if (
    routing.includes(name) ||
    ['RepairSharing', 'ConfigureResources', 'UpdateResources', 'StopForUpgrade'].includes(kind)
  )
    assert(contracts.has(name), 'Missing request or result ' + name);
}
const desktop = commands.filter((c) => c.client === 'Desktop').map((c) => c.name);
const union = (names) => names.map((name) => JSON.stringify(name)).join(' | ');
const target = 'src/serviceMethods.ts';
const source = `// Generated from the protocol registry and service/api.schema.json by tools/Check-ServiceCommands.mjs --write.
import type {CapturePlan} from './graph/capture';
import type {DisplayNames} from './graph/displayNames';
import type {ResourceFilePlan} from './graph/resources';
import type {ServiceSnapshot, ResourceScheduleVersion, ConfigValidationResult as Validation, ResourceStatus} from './serviceClient';
import type {Health} from './useSharingHealth';
import type {RoutingReceipt as Receipt} from './runtimeSession';
type Ticket = {ticket:string};
type Readiness={ready:boolean;busy:boolean};
type ScheduleVersion=ResourceScheduleVersion;
type Upload={upload:string};
type Received={received:number};
type ImportResult=ResourceStatus|null;
type Preparation={transactionId:string;revision:number};
type Job={job:number};
export type RoutingMethod=${union(routing)};
export type ServiceMethod=${union(desktop)};
export type Contracts={${[...contracts].map(([name, contract]) => JSON.stringify(name) + ':' + contract).join(';')}};
`;
const generated = await format(source, { ...(await resolveConfig(target)), filepath: target });
if (process.argv.includes('--write')) writeFileSync(target, generated);
else if (read(target) !== generated)
  throw new Error(
    'Regenerate the service contract using node tools/Check-ServiceCommands.mjs --write',
  );
console.log(
  commands.length + ' registered commands, ' + contracts.size + ' typed request/result pairs.',
);
