import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { captureArtCritiqueContracts, captureMultiArtCritiqueFixture, captureOptionArtCritiqueFixture } from "./fixtures/team-art-critique-contract-export.mjs";

test("团队服务端阶段契约与个人批改阶段一致", async () => {
    const expected = JSON.parse(await readFile(new URL("../../backend/internal/team/art_critique_contract.json", import.meta.url), "utf8"));
    const texts = {};
    const actual = await captureArtCritiqueContracts(texts);
    const expectedTexts = JSON.parse(await readFile(new URL("../../backend/internal/team/art_critique_test_texts.json", import.meta.url), "utf8"));
    expect(Object.keys(actual.stages)).toHaveLength(9);
    expect(actual).toEqual(expected);
    expect(texts).toEqual(expectedTexts);
    const multi = JSON.parse(await readFile(new URL("../../backend/internal/team/art_critique_test_multi.json", import.meta.url), "utf8"));
    expect(await captureMultiArtCritiqueFixture()).toEqual(multi);
    const option = JSON.parse(await readFile(new URL("../../backend/internal/team/art_critique_test_option.json", import.meta.url), "utf8"));
    expect(await captureOptionArtCritiqueFixture()).toEqual(option);
});
