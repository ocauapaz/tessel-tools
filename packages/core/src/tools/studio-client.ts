import { BridgeService, REQUEST_TIMEOUT, REQUEST_TIMEOUT_AFTER_DELIVERY } from '../bridge-service.js';

export class StudioHttpClient {
  private bridge: BridgeService;

  constructor(bridge: BridgeService) {
    this.bridge = bridge;
  }

  async request(
    endpoint: string,
    data: any,
    targetInstanceId: string,
    targetRole: string,
    timeoutMs?: number,
  ): Promise<any> {
    try {
      const response = await this.bridge.sendRequest(endpoint, data, targetInstanceId, targetRole, timeoutMs);
      // A runtime built before this server added an endpoint has no handler
      // for it, and says only "Unknown endpoint". Said plainly, so neither the
      // agent nor the user takes it for a fault in the place and works round it.
      if (response?.error === `Unknown endpoint: ${endpoint}`) {
        return {
          error: `The runtime this MCP server loads into Studio is older than the server: it has no ${endpoint}, so nothing was done. `
            + 'Update or build the server again, start it again, and retry.',
          errorCode: 'plugin_outdated',
        };
      }
      return response;
    } catch (error) {
      // Checked by content rather than equality: a proxy-mode server receives
      // the primary's error wrapped in its own proxy failure text.
      const message = error instanceof Error ? error.message : '';
      if (message.includes(REQUEST_TIMEOUT_AFTER_DELIVERY)) {
        throw new Error(
          `Studio received ${endpoint} but did not answer in time, so it may already have been applied. `
          + 'Read the target back before repeating a change.'
        );
      }
      if (message.includes(REQUEST_TIMEOUT)) {
        throw new Error(
          `Studio did not take ${endpoint} in time, so nothing was done. It may be busy or closed. `
          + 'Look at it, and check that its MCP server is on, in the Assistant settings, before you retry.'
        );
      }
      throw error;
    }
  }
}
