import { describe, expect, it } from 'vitest';
import { formatModelDisplay } from './formatModel';

describe('formatModelDisplay', () => {
  it('returns null for empty input', () => {
    expect(formatModelDisplay('')).toBeNull();
    expect(formatModelDisplay('   ')).toBeNull();
    expect(formatModelDisplay(undefined)).toBeNull();
    expect(formatModelDisplay(null)).toBeNull();
  });

  it('strips duplicated provider and org prefixes from 3-segment keys', () => {
    expect(formatModelDisplay('nividia/nvidia/nemotron-3-ultra-550b-a55b')).toEqual({
      label: 'nemotron-3-ultra-550b-a55b',
      provider: 'nividia',
      tooltip: 'nvidia/nemotron-3-ultra-550b-a55b (nividia)',
    });
  });

  it('strips provider prefix from 2-segment keys', () => {
    expect(formatModelDisplay('volceengine/deepseek-v4-flash')).toEqual({
      label: 'deepseek-v4-flash',
      provider: 'volceengine',
      tooltip: 'deepseek-v4-flash (volceengine)',
    });
  });

  it('handles bare model ids cleanly', () => {
    expect(formatModelDisplay('gpt-4o')).toEqual({
      label: 'gpt-4o',
      tooltip: 'gpt-4o',
    });
  });
});
