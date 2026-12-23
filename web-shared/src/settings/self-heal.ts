// The Self-heal settings page model: the keys it writes (their bounds come from
// the config schema, their questions from `ask-first`).

export const SELF_HEAL_KEYS = {
  wifiEnabled: "network.wifi_selfheal.enabled",
  failThreshold: "network.wifi_selfheal.fail_threshold",
  cooldown: "network.wifi_selfheal.cooldown_s",
  usbEnabled: "video.usb_recovery.enabled",
  powerCycle: "video.usb_recovery.allow_ppps",
} as const;
