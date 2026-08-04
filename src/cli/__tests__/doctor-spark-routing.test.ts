import { describe, it, beforeEach, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

import { checkSparkRouting } from '../doctor.js';

const SPARK_DEFAULT = 'gpt-5.6-luna';

const SPARK_ENV_KEYS = [
  'OMX_DEFAULT_SPARK_MODEL',
  'OMX_SPARK_MODEL',
  'OMX_DEFAULT_STANDARD_MODEL',
  'OMX_DEFAULT_FRONTIER_MODEL',
] as const;

const saved = new Map<string, string | undefined>();

function makePaths(codexHomeDir: string) {
  const agentsDir = join(codexHomeDir, 'agents');
  return {
    codexHomeDir,
    configPath: join(codexHomeDir, 'config.toml'),
    hooksPath: join(codexHomeDir, 'hooks'),
    promptsDir: join(codexHomeDir, 'prompts'),
    skillsDir: join(codexHomeDir, 'skills'),
    agentsDir,
    stateDir: join(codexHomeDir, 'state'),
  };
}

let workDir: string;

beforeEach(() => {
  for (const key of SPARK_ENV_KEYS) {
    saved.set(key, process.env[key]);
    delete process.env[key];
  }
  workDir = mkdtempSync(join(tmpdir(), 'omx-doctor-spark-'));
  mkdirSync(join(workDir, 'agents'), { recursive: true });
});

afterEach(() => {
  for (const key of SPARK_ENV_KEYS) {
    const value = saved.get(key);
    if (typeof value === 'string') process.env[key] = value;
    else delete process.env[key];
  }
  rmSync(workDir, { recursive: true, force: true });
});

function writeExploreToml(body: string): void {
  writeFileSync(join(workDir, 'agents', 'explore.toml'), body);
}

function useStandardCompatibleRouting(): void {
  process.env.OMX_DEFAULT_STANDARD_MODEL = SPARK_DEFAULT;
}

describe('checkSparkRouting', () => {
  it('reports standard-compatible child routing when Spark and standard resolve to the same model', () => {
    useStandardCompatibleRouting();
    writeExploreToml(
      `name = "explore"\nmodel = "${SPARK_DEFAULT}"\n`,
    );
    const result = checkSparkRouting(makePaths(workDir));
    assert.equal(result.status, 'pass');
    assert.match(result.message, new RegExp(SPARK_DEFAULT));
    assert.match(result.message, /standard-compatible child routing/);
    assert.match(result.message, /omx sparkshell.*explicit opt-in/);
    assert.match(result.message, /native fast agent\(s\) wired/);
    assert.doesNotMatch(result.message, /Spark-lane native agent\(s\) wired/);
    assert.doesNotMatch(result.message, /If Spark quota is still unused/);
    assert.match(result.message, /spark=/);
  });

  it('reports .omx-config.json as the source for its Spark env override', () => {
    writeFileSync(join(workDir, '.omx-config.json'), JSON.stringify({
      env: { OMX_DEFAULT_SPARK_MODEL: 'spark-from-omx-config' },
    }));
    writeExploreToml('name = "explore"\nmodel = "spark-from-omx-config"\n');

    const result = checkSparkRouting(makePaths(workDir));
    assert.match(result.message, /source: \.omx-config\.json env/);
  });

  it('reports models.team_low_complexity as the source for a low-complexity Spark override', () => {
    writeFileSync(join(workDir, '.omx-config.json'), JSON.stringify({
      models: { team_low_complexity: 'custom-spark' },
    }));
    writeExploreToml('name = "explore"\nmodel = "custom-spark"\n');

    const result = checkSparkRouting(makePaths(workDir));
    assert.match(result.message, /source: \.omx-config\.json models\.team_low_complexity/);
  });

  it('warns when the standard-compatible fast agent toml is missing', () => {
    useStandardCompatibleRouting();
    const result = checkSparkRouting(makePaths(workDir));
    assert.equal(result.status, 'warn');
    assert.match(result.message, /standard-compatible child routing/);
    assert.match(result.message, /omx sparkshell.*explicit opt-in/);
    assert.match(result.message, /explore\.toml is missing/);
    assert.match(result.message, /omx setup --force/);
    assert.doesNotMatch(result.message, /Spark quota/);
  });

  it('warns when the installed model diverges from the resolved standard-compatible model', () => {
    useStandardCompatibleRouting();
    writeExploreToml(`name = "explore"\nmodel = "gpt-5.6-terra"\n`);
    const result = checkSparkRouting(makePaths(workDir));
    assert.equal(result.status, 'warn');
    assert.match(result.message, /gpt-5\.6-terra/);
    assert.match(result.message, /resolved standard-compatible model/);
    assert.doesNotMatch(result.message, /Spark quota/);
    assert.match(result.message, /stale install/);
  });

  it('passes and reports intentional explore model override instead of stale spark guidance', () => {
    useStandardCompatibleRouting();
    writeFileSync(join(workDir, '.omx-config.json'), JSON.stringify({
      agentModels: {
        explore: 'gpt-5.6-sol-explore',
      },
    }));
    writeExploreToml('name = "explore"\nmodel = "gpt-5.6-sol-explore"\n');

    const result = checkSparkRouting(makePaths(workDir));

    assert.equal(result.status, 'pass');
    assert.match(result.message, /agentModels override/);
    assert.match(result.message, /gpt-5\.6-sol-explore/);
    assert.doesNotMatch(result.message, /stale install/);
  });

  it('warns when the standard-compatible fast agent routes through a non-default provider', () => {
    useStandardCompatibleRouting();
    writeExploreToml(
      `name = "explore"\nmodel = "${SPARK_DEFAULT}"\nmodel_provider = "my-proxy"\n`,
    );
    const result = checkSparkRouting(makePaths(workDir));
    assert.equal(result.status, 'warn');
    assert.match(result.message, /non-default model_provider/);
    assert.match(result.message, /my-proxy/);
    assert.match(result.message, /standard-compatible child routing/);
    assert.doesNotMatch(result.message, /Spark quota/);
  });

  it('preserves separate Spark quota diagnostics when Spark differs from standard', () => {
    process.env.OMX_DEFAULT_STANDARD_MODEL = 'gpt-5.6-terra';
    writeExploreToml(
      `name = "explore"\nmodel = "${SPARK_DEFAULT}"\n`,
    );

    const result = checkSparkRouting(makePaths(workDir));

    assert.equal(result.status, 'pass');
    assert.match(result.message, /Spark-lane native agent\(s\) wired/);
    assert.match(result.message, /If Spark quota is still unused/);
  });

  it('preserves separate Spark mismatch diagnostics when Spark differs from standard', () => {
    process.env.OMX_DEFAULT_STANDARD_MODEL = 'gpt-5.6-terra';
    writeExploreToml('name = "explore"\nmodel = "gpt-5.6-terra"\n');

    const result = checkSparkRouting(makePaths(workDir));

    assert.equal(result.status, 'warn');
    assert.match(result.message, /Spark lane issue\(s\)/);
    assert.match(result.message, /resolved Spark model/);
  });

  it('preserves separate Spark provider diagnostics when Spark differs from standard', () => {
    process.env.OMX_DEFAULT_STANDARD_MODEL = 'gpt-5.6-terra';
    writeExploreToml(
      `name = "explore"\nmodel = "${SPARK_DEFAULT}"\nmodel_provider = "my-proxy"\n`,
    );

    const result = checkSparkRouting(makePaths(workDir));

    assert.equal(result.status, 'warn');
    assert.match(result.message, /routes Spark via non-default model_provider/);
    assert.match(result.message, /native Codex Spark quota/);
  });
});
