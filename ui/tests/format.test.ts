import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import {
  clampReference,
  fmtCents,
  fmtHz,
  fmtNumber,
  parseReference,
  resolveMicSettingsTarget,
} from '../src/lib/format';

describe('localized numbers', () => {
  it('uses comma in RU and dot in EN', () => {
    expect(fmtNumber(82.41, 1, 'ru')).toBe('82,4');
    expect(fmtNumber(82.41, 1, 'en')).toBe('82.4');
    expect(fmtHz(442, 'ru')).toBe('442,0');
    expect(fmtHz(442, 'en')).toBe('442.0');
  });
});

describe('cents formatting', () => {
  it('no leading zero, typographic minus, explicit plus', () => {
    expect(fmtCents(-7)).toBe('−7');
    expect(fmtCents(12)).toBe('+12');
    expect(fmtCents(0)).toBe('0');
    expect(fmtCents(-0.4)).toBe('0');
    expect(fmtCents(-7.6)).toBe('−8');
  });
});

describe('reference input', () => {
  it('accepts comma and dot, rounds to 0.1, clamps 400-480', () => {
    expect(parseReference('442')).toBe(442);
    expect(parseReference('442,0')).toBe(442);
    expect(parseReference('442.05')).toBe(442.1);
    expect(parseReference(' 441,55 ')).toBe(441.6);
    expect(parseReference('500')).toBe(480);
    expect(parseReference('300')).toBe(400);
    expect(parseReference('abc')).toBeNull();
    expect(parseReference('')).toBeNull();
    expect(parseReference('-440')).toBeNull();
    expect(clampReference(440.04)).toBe(440);
  });
});

describe('mic settings URL and capability allow-list (P0-1)', () => {
  it('resolves mic settings targets by platform and hides on Linux', () => {
    expect(resolveMicSettingsTarget('android', 'Linux')).toBe('android');
    expect(resolveMicSettingsTarget('desktop', 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)')).toBe(
      'ms-settings:privacy-microphone',
    );
    expect(resolveMicSettingsTarget('desktop', 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)')).toBe(
      'x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone',
    );
    expect(resolveMicSettingsTarget('desktop', 'Mozilla/5.0 (X11; Linux x86_64)')).toBeNull();
  });

  it('capabilities allow both macOS and Windows mic settings URLs', () => {
    const capPath = resolve(process.cwd(), '../src-tauri/capabilities/default.json');
    const cap = JSON.parse(readFileSync(capPath, 'utf8')) as {
      permissions: Array<string | { identifier: string; allow?: Array<{ url: string }> }>;
    };
    const opener = cap.permissions.find(
      (p) => typeof p === 'object' && p.identifier === 'opener:allow-open-url',
    ) as { allow?: Array<{ url: string }> } | undefined;
    const urls = (opener?.allow ?? []).map((a) => a.url);
    expect(urls).toContain('x-apple.systempreferences:*');
    expect(urls).toContain('ms-settings:*');
  });
});