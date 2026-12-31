import assert from 'node:assert/strict';
import { describe, test } from 'node:test';
import type { MasterPower, MasterPowerAction, SplitterPort } from '../frontend/src/api/client.ts';
import { defaultPortChoice, defaultPower, isPortHeld } from '../frontend/src/components/splitPort.ts';

const ALL: MasterPowerAction[] = ['restart', 'stop', 'kill'];

const port = (uuid: string, inUse: boolean): SplitterPort => ({
  uuid,
  ip: '172.30.0.1',
  ip_alias: null,
  port: 25701,
  notes: null,
  in_use: inUse,
});

/** What the dialog has selected when the user touches nothing. */
function defaults({
  ports,
  state = 'running',
  newPort = true,
  preset = 'none',
  allowed = ALL,
}: {
  ports: SplitterPort[];
  state?: string;
  newPort?: boolean;
  preset?: MasterPower;
  allowed?: MasterPowerAction[];
}) {
  const choice = defaultPortChoice(ports, state, preset !== 'none', newPort);
  const chosen = choice.type === 'master' ? ports.find((p) => p.uuid === choice.allocation_uuid) : undefined;
  const held = !!chosen && isPortHeld(chosen, state);
  return { port: chosen?.uuid ?? 'new', held, power: defaultPower(preset, held, allowed) };
}

describe('the New split defaults', () => {
  test('a running master keeps its spare port and is left alone', () => {
    assert.deepEqual(defaults({ ports: [port('a', true)] }), { port: 'new', held: false, power: 'none' });
    assert.deepEqual(defaults({ ports: [port('a', true)], allowed: [] }), { port: 'new', held: false, power: 'none' });
  });

  test('an offline master gives away its spare port', () => {
    assert.deepEqual(defaults({ ports: [port('a', false)], state: 'offline' }), {
      port: 'a',
      held: false,
      power: 'none',
    });
  });

  test('a starting master holds its ports before its container shows them', () => {
    assert.equal(defaults({ ports: [port('a', false)], state: 'starting' }).port, 'new');
  });

  test('of several spare ports the first one nobody holds is taken', () => {
    assert.equal(defaults({ ports: [port('a', true), port('b', false), port('c', false)] }).port, 'b');
    assert.equal(defaults({ ports: [port('a', true), port('b', true)] }).port, 'new');
  });

  test('without a new port the master has to restart', () => {
    assert.deepEqual(defaults({ ports: [port('a', true), port('b', true)], newPort: false }), {
      port: 'a',
      held: true,
      power: 'restart',
    });
  });

  test('a restart that is not allowed is never preselected', () => {
    for (const allowed of [[], ['stop', 'kill']] as MasterPowerAction[][]) {
      assert.deepEqual(defaults({ ports: [port('a', true)], newPort: false, allowed }), {
        port: 'a',
        held: true,
        power: 'none',
      });
    }
  });

  test("the admin's preselected action stays and frees the spare port", () => {
    assert.deepEqual(defaults({ ports: [port('a', true)], preset: 'stop' }), { port: 'a', held: true, power: 'stop' });
  });

  test('without spare ports the split gets a new one', () => {
    assert.deepEqual(defaults({ ports: [], newPort: false }), { port: 'new', held: false, power: 'none' });
  });
});
