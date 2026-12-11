export {
  TailscaleQrCard,
  type CopyStatus,
  type TailscaleQrCardProps,
} from "./TailscaleQrCard";

export {
  deriveTailscalePairingInfo,
  TAILSCALE_PAIRING_CARD_ID,
  TailscalePairingCard,
  type LocalTailscaleStatus,
  type TailscalePairingCardProps,
  type TailscalePairingInfo,
} from "./TailscalePairingCard";

export {
  DEFAULT_PHONE_SETUP_TIPS,
  encodeQrMatrix,
  MAX_PAIRING_URL_BYTES,
  QR_QUIET_ZONE_MODULES,
  qrMatrixToSvgPath,
  validateTailscalePairingUrl,
  type ParsedMagicDnsUrl,
  type PhoneSetupTip,
  type QrMatrix,
  type TailscaleUrlErrorCode,
  type TailscaleUrlValidation,
} from "./tailscaleQrModel";
