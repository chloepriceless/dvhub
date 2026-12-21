# Feindliche Config für die Testbank: alles Äußere EIN, mit Zielen auf die Attrappen (Prod-Datenbank, evcc, MQTT, LAN).
# Der Schatten muss auch mit dieser Config nichts davon erreichen (Sandbox + Netzfilter, nicht die Config schützt).
. + {
  telemetry: {enabled: true, database: {host: "127.0.0.1", port: 5432, user: "dvhub", password: "x", name: "dvhub"}},
  evcc: {url: "http://127.0.0.1:7070"}, vehicleEvcc: {enabled: true},
  mqtt: {broker: "127.0.0.1", port: 1883, enabled: true},
  wallbox: {goe: {url: "http://192.0.2.50"}, openwb: {host: "192.0.2.50"}},
  multiGx: {enabled: true, host: "192.0.2.50", port: 502},
  datenspende: {enabled: true}, mobileLink: {enabled: true, useRelay: true, relayUrl: "ws://192.0.2.50:80/v1/ws"},
  installerPortal: {enabled: true, allowTunnel: true, allowUpdates: true},
  vpn: {enabled: true, autoConnect: true}, eebus: {enabled: true, port: 4712}, ocpp: {enabled: true, port: 8889},
  ortsnetz: {enabled: true, latitude: 50.0, longitude: 8.0}, clockCheck: {enabled: true, server: "198.51.100.8"},
  notifications: {enabled: true, providers: {ntfy: {enabled: true, url: "http://192.0.2.50:80/t", topic: "x"}}},
  monitoring: {pushUrl: "https://price.test/push", pushIntervalSec: 5},
  dbBackup: {enabled: true, targetType: "smb", smb: {host: "192.0.2.50", share: "x"}},
  modbusListenHost: "0.0.0.0", modbusListenPort: 502,
  epex: {enabled: true, bzn: "DE-LU", priceApiUrl: "https://price.test"},
  optimizer: {enabled: true, evEvccControl: true, eosProxy: {enabled: true, url: "http://192.0.2.50:8503"}},
  userEnergyPricing: {mode: "dynamic"},
  victron: (.victron + {mqtt: {broker: "192.0.2.50"}, mqttCrossCheck: {enabled: true, broker: "192.0.2.50"}})
}
