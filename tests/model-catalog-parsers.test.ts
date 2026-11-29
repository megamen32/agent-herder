import { describe, expect, it } from "vitest";
import {
  ids, parseClaudeSupportedModels, parseCodexModelList, parseFastAgentConfig,
  parseFastAgentModels, parseOpenCodeModels, parseQoderListModels, parseZcodeCatalog,
} from "../src/model-catalog/parsers.js";

describe("native catalog formats", () => {
  it("projects selectable ids, configured references and CLI readiness", () => {
    expect(parseCodexModelList({data: [{model:"x"}, {id:"preferred", isDefault:true}, {id:"off", hidden:true}]}))
      .toEqual([{id:"preferred", isDefault:true}, {id:"x", isDefault:false}]);
    expect(ids(parseClaudeSupportedModels([{value:"sonnet", resolvedModel:"wire-id", displayName:"Sonnet"}, {value:"sonnet"}])))
      .toEqual(["sonnet", "wire-id"]);
    expect(ids(parseQoderListModels("Model\r\n----\r\nLite\r\nLite\nerror reading model list"))).toEqual(["Lite"]);
    expect(ids(parseOpenCodeModels([{providerID:"gateway", modelID:"wire", id:"alias"}]))).toEqual(["gateway/wire"]);
    expect(ids(parseZcodeCatalog({settings:{model:{available:[{ref:{providerId:"provider", modelId:"active"}}]}}})))
      .toEqual(["provider/active"]);
    expect(ids(parseFastAgentModels([{key_status:"missing", expanded:"unready"}, {key_status:"available", expanded:"provider.active"}])))
      .toEqual(["provider.active"]);
    expect(ids(parseFastAgentConfig({default_model:"one",model_references:{project:{smart:"two", alias:"one"}, system:{last_used:"historical"}}}))).toEqual(["one","two"]);
  });
  it.each([parseCodexModelList, parseClaudeSupportedModels, parseQoderListModels, parseOpenCodeModels,
    parseZcodeCatalog, parseFastAgentModels, parseFastAgentConfig])("ignores malformed input in %s", parse => {
    for (const malformed of [null, 37, {data: {}}, [null, {}, 3]]) expect(parse(malformed)).toEqual([]);
  });
});
