import { describe, expect, it } from 'vitest';
import { computeAutoLayout, slugifyStepKey } from './autoLayout';
import {
  draftToReactFlow,
  extractAvailableVariables,
  reactFlowToDraft,
} from './converters';
import { getAdkTemplates } from './templates';

describe('ADK workflow converters & auto-layout', () => {
  it('round-trips all ADK starter templates without losing steps, edges, or router branch guards', () => {
    for (const template of getAdkTemplates()) {
      const { nodes, edges } = draftToReactFlow(template.draft);
      expect(nodes.length).toBe(template.draft.steps.length);

      const rebuilt = reactFlowToDraft(template.draft, nodes, edges);
      expect(rebuilt.steps.length).toBe(template.draft.steps.length);

      for (const originalStep of template.draft.steps) {
        const roundTripped = rebuilt.steps.find((s) => s.key === originalStep.key);
        expect(roundTripped).toBeDefined();
        expect(roundTripped?.kind).toBe(originalStep.kind);
        expect(roundTripped?.after).toEqual(originalStep.after);
        expect(roundTripped?.output_key).toBe(originalStep.output_key);
        if (originalStep.when) {
          expect(roundTripped?.when).toEqual(originalStep.when);
        }
      }
    }
  });

  it('computes deterministic hierarchical positions for parallel fan-out + join', () => {
    const parallel = getAdkTemplates().find((t) => t.id === 'parallel')!;
    const positions = computeAutoLayout(parallel.draft.steps);
    expect(positions.tech_analyst.y).toBe(positions.product_analyst.y);
    expect(positions.tech_analyst.x).not.toBe(positions.product_analyst.x);
    expect(positions.synthesizer.y).toBeGreaterThan(positions.tech_analyst.y);
  });

  it('slugifies labels into unique human-readable step keys', () => {
    const existing = new Set(['researcher', 'researcher_2']);
    expect(slugifyStepKey('Researcher', existing)).toBe('researcher_3');
    expect(slugifyStepKey('Market Analyst!', existing)).toBe('market_analyst');
  });

  it('extracts upstream output_key variable chips for prompt templates', () => {
    const seq = getAdkTemplates().find((t) => t.id === 'sequential')!;
    const chips = extractAvailableVariables(seq.draft.steps, 'reviewer');
    const tokens = chips.map((c) => c.token);
    expect(tokens).toContain('{{input}}');
    expect(tokens).toContain('{{research_notes}}');
    expect(tokens).toContain('{{draft_doc}}');
    expect(tokens).not.toContain('{{final_answer}}');
  });
});
