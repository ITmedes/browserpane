import { ValidationError } from './errors.js';
import { validateCaptureScale, validateCaptureSize } from './display-options-validator.js';

interface ConnectOptionsLike {
  container?: unknown;
  gatewayUrl?: unknown;
  accessToken?: unknown;
  connectTicket?: unknown;
  token?: unknown;
  captureScale?: unknown;
  captureSize?: unknown;
}

export class SessionConnectOptionsValidator {
  static validate(options: ConnectOptionsLike | null | undefined): void {
    if (!options || !(options.container instanceof HTMLElement)) {
      throw new ValidationError(
        'bpane.connect.invalid_container',
        'BpaneSession.connect requires a valid container HTMLElement',
      );
    }
    if (typeof options.gatewayUrl !== 'string' || options.gatewayUrl.trim() === '') {
      throw new ValidationError(
        'bpane.connect.invalid_gateway_url',
        'BpaneSession.connect requires a non-empty gatewayUrl',
      );
    }
    const credential = typeof options.connectTicket === 'string'
      ? options.connectTicket
      : typeof options.accessToken === 'string'
      ? options.accessToken
      : typeof options.token === 'string'
        ? options.token
        : null;
    if (typeof credential !== 'string' || credential.trim() === '') {
      throw new ValidationError(
        'bpane.connect.invalid_access_token',
        'BpaneSession.connect requires a non-empty connectTicket, accessToken, or token',
      );
    }
    validateCaptureScale(options.captureScale);
    validateCaptureSize(options.captureSize);
  }
}
