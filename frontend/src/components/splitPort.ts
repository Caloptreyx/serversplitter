import type { MasterPower, MasterPowerAction, PortChoice, SplitterPort } from '../api/client.ts';

/**
 * Whether the running master still holds `port`: Docker frees a container's ports only when it stops, so a
 * split can't start on it before the master restarts or stops. A starting master may not have its
 * container yet, but is about to take all its ports.
 */
export function isPortHeld(port: SplitterPort, masterState: string | null): boolean {
  return port.in_use || masterState === 'starting';
}

/**
 * The port a new split takes unless the user picks another: a spare port it can start on right away, then a
 * new port. A held one only when the master gets a power action anyway (`releasing`) or nothing else is
 * left. The API does the same when a request names no port.
 */
export function defaultPortChoice(
  ports: SplitterPort[],
  masterState: string | null,
  releasing: boolean,
  newPortAvailable: boolean,
): PortChoice {
  const free = ports.find((port) => !isPortHeld(port, masterState));
  const spare = free ?? (releasing || !newPortAvailable ? ports[0] : undefined);
  return spare ? { type: 'master', allocation_uuid: spare.uuid } : { type: 'node' };
}

/** The preselected power action: the admin's, or a restart when the split needs it to start and it's allowed. */
export function defaultPower(preset: MasterPower, needsRelease: boolean, allowed: MasterPowerAction[]): MasterPower {
  return needsRelease && preset === 'none' && allowed.includes('restart') ? 'restart' : preset;
}
