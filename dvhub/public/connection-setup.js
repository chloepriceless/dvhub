// Issue #59: Verbindung je Hersteller — ein Baustein für die Ersteinrichtung (onboarding.js)
// und den Einrichtungs-Assistenten (setup.js). Die Herstellerliste samt „(Beta)“, Beta-Hinweis
// und Ladefehlern kommt vom Server; hier steht, welche Felder ein Profil hat und wann sie gültig sind.
(function (root) {
  'use strict';

  const BROKER = 'victron.mqtt.broker';
  const TOPIC_PREFIX = 'victron.mqtt.topicPrefix';
  const HOST = 'victron.host';
  const BROKER_URL = /^(?:mqtts?|wss?):\/\/(?:[^\s/]*@)?(?:\[[0-9a-f:.%]+\]|[^\s/:?#@[\]]+)(?::(\d{1,5}))?(?:[/?#]\S*)?$/i;

  const text = (v) => String(v ?? '').trim();

  /** Zeigt dieser Hersteller das Feld? Alles außer den Verbindungsfeldern: ja. */
  function visible(manufacturer, path) {
    if (path === HOST) return manufacturer !== 'dvhub-mqtt';
    if (path === BROKER) return manufacturer === 'bridge-mqtt' || manufacturer === 'dvhub-mqtt';
    if (path === TOPIC_PREFIX) return manufacturer === 'dvhub-mqtt';
    return true;
  }

  function brokerError(value) {
    const m = BROKER_URL.exec(text(value));
    if (!text(value) || (m && (m[1] === undefined || (Number(m[1]) >= 1 && Number(m[1]) <= 65535)))) return '';
    return 'Bitte eine Broker-Adresse wie mqtt://192.168.1.5:1883 eingeben.';
  }

  /** Fehler je Feld (`host`, `broker`, `topicPrefix`); leeres Objekt = gültig. */
  function validate({ manufacturer, host, broker, topicPrefix }) {
    const errors = {};
    if (visible(manufacturer, TOPIC_PREFIX) && /[#+\0]/.test(text(topicPrefix))) {
      errors.topicPrefix = 'Das Topic-Prefix darf weder # noch + enthalten.';
    }
    const ownBroker = visible(manufacturer, BROKER) ? text(broker) : '';
    if (ownBroker && brokerError(ownBroker)) errors.broker = brokerError(ownBroker);
    // Die Bridge nimmt die Anlagenadresse nur als Broker, wenn keiner eingetragen ist.
    if (visible(manufacturer, HOST) && !text(host) && !(manufacturer === 'bridge-mqtt' && ownBroker)) {
      errors.host = manufacturer === 'bridge-mqtt'
        ? 'Bitte die Anlagenadresse oder eine Broker-Adresse eingeben.'
        : 'Bitte die Anlagenadresse eingeben.';
    }
    return errors;
  }

  function options(list) {
    return list?.length ? list : [{ value: 'victron', label: 'Victron' }];
  }

  function hint(list, betaHint, manufacturer) {
    const option = options(list).find((o) => o.value === manufacturer);
    if (option?.error) return `Dieses Profil lässt sich nicht laden: ${option.error}. Bitte einen anderen Hersteller wählen.`;
    return option?.beta ? (betaHint || '') : '';
  }

  root.DVhubConnection = { visible, validate, brokerError, options, hint };
})(typeof window !== 'undefined' ? window : globalThis);
