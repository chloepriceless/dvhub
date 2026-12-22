// Teil 4 von 8 (siehe fixtures/ev-wochenplan-zufall.js).
import test from 'node:test';
import { pruefePlaeneGleich, pruefeRueckumrechnung } from './fixtures/ev-wochenplan-zufall.js';

test('Äquivalenz: alte Pläne verlustfrei umgerechnet planen über 2 Wochen genau gleich (Teil 4/8)', () => pruefePlaeneGleich(3));
test('Äquivalenz: Rückumrechnung in das alte Format (für 1.0.9) plant dasselbe wie die neue Zeile (Teil 4/8)', () => pruefeRueckumrechnung(3));
