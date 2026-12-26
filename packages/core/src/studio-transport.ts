export interface StudioSession {
  logicalSessionId: string;
  physicalSessionId: string;
}

export interface StudioQueuedRequest {
  requestId: string;
  logicalSessionId: string;
  target: string;
  endpoint: string;
  data: unknown;
}

export interface StudioTransportQueue {
  claimNextRequestForPhysical(physicalSessionId: string, claimOwner: string): StudioQueuedRequest | null;
  releaseDeliveryClaims(claimOwner: string): void;
  onRequestAvailable(listener: (physicalSessionId: string) => void): () => void;
  onSessionClosed(listener: (session: StudioSession) => void): () => void;
  setDeliveryActive(physicalSessionId: string, owner: string, active: boolean): void;
  /** Whether the session is still registered. */
  updateInstanceActivity(pluginSessionId: string): boolean;
}
