// extractor_test.go 验证压缩 bundle 的字段、别名、服务和合并提取行为。
package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// TestParseFieldObjectSupportsShorthandType 验证字段类型简写可以解析。
func TestParseFieldObjectSupportsShorthandType(t *testing.T) {
	field, err := parseFieldObject(`{no:4,name:"file_not_found",kind:"message",T,oneof:"result"}`)
	if err != nil {
		t.Fatalf("parse shorthand T: %v", err)
	}
	if field.T != "T" {
		t.Fatalf("parsed shorthand T as %#v, want T", field.T)
	}
}

// TestWebpackExportAliasResolvesServiceMessageType 验证 Webpack 导出别名可解析服务消息。
func TestWebpackExportAliasResolvesServiceMessageType(t *testing.T) {
	const bundle = `
1:(e,t,n)=>{
  n.d(t,{KS:()=>T,_B:()=>r});
  var r;
  class T {}
  T.typeName="agent.v1.AgentClientMessage";
  n.proto3.util.setEnumType(r,"agent.v1.DiagnosticSeverity",[]);
},
2:(e,t,n)=>{
  var r=n(1);
  const service={typeName:"agent.v1.AgentService",methods:{run:{name:"Run",I:r.KS,O:r.KS,kind:n.MethodKind.BiDiStreaming}}};
}`

	moduleStarts := buildModuleStarts(bundle)
	messages := []Message{{
		TypeName:     "agent.v1.AgentClientMessage",
		VarName:      "T",
		InternalName: "T",
		Package:      "agent.v1",
		Pos:          35,
		ModuleStart:  moduleStartForPos(moduleStarts, 35),
	}}
	enums := []Enum{{
		TypeName:    "agent.v1.DiagnosticSeverity",
		VarName:     "r",
		Package:     "agent.v1",
		Pos:         100,
		ModuleStart: moduleStartForPos(moduleStarts, 100),
	}}

	resolver := newTypeResolver(messages, enums, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	resolver.moduleImports = buildModuleImportIndex(bundle, moduleStarts)
	typeName, ok := resolver.ResolveTypeName("r.KS", len(bundle)-1, moduleStartForPos(moduleStarts, len(bundle)-1), "agent.v1", "message")
	if !ok {
		t.Fatal("expected webpack export alias to resolve")
	}
	if typeName != "agent.v1.AgentClientMessage" {
		t.Fatalf("resolved r.KS to %q, want agent.v1.AgentClientMessage", typeName)
	}
}

// TestResolverPrefersExpectedKindOverCurrentPackage 验证类型类别优先于当前包候选。
func TestResolverPrefersExpectedKindOverCurrentPackage(t *testing.T) {
	resolver := &TypeResolver{bySymbol: map[string][]symbolDef{
		"nt": {
			{TypeName: "git_forge.v1.GetTagResponse", Kind: "message", Pos: 10, ModuleStart: 1},
			{TypeName: "origin.v1.TeamGroupKind", Kind: "enum", Pos: 20, ModuleStart: 1},
		},
	}}

	typeName, ok := resolver.ResolveTypeName("nt", 30, 1, "origin.v1", "message")
	if !ok {
		t.Fatal("expected cross-package message type to resolve")
	}
	if typeName != "git_forge.v1.GetTagResponse" {
		t.Fatalf("resolved nt to %q, want git_forge.v1.GetTagResponse", typeName)
	}
}

// TestModernFactorySyntaxExtractsInAppAdServiceTypes 验证现代工厂语法提取完整服务类型。
func TestModernFactorySyntaxExtractsInAppAdServiceTypes(t *testing.T) {
	const bundle = `
42:(e,t,n)=>{
  var HasSeenAdRequest=n.makeMessageType("aiserver.v1.HasSeenAdRequest",()=>[{no:1,name:"ad_id",kind:"scalar",T:9}]),
      HasSeenAdResponse=n.makeMessageType("aiserver.v1.HasSeenAdResponse",()=>[{no:1,name:"has_seen",kind:"scalar",T:8}]),
      MarkAdAsSeenResponse=n.makeMessageType("aiserver.v1.MarkAdAsSeenResponse",[]),
      Placement=n.makeEnum("aiserver.v1.InAppAdPlacement",[{no:0,name:"IN_APP_AD_PLACEMENT_UNSPECIFIED",localName:"UNSPECIFIED"}]),
      InAppAdService={typeName:"aiserver.v1.InAppAdService",methods:{hasSeenAd:{name:"HasSeenAd",I:HasSeenAdRequest,O:HasSeenAdResponse,kind:n.MethodKind.Unary},markAdAsSeen:{name:"MarkAdAsSeen",I:HasSeenAdRequest,O:MarkAdAsSeenResponse,kind:n.MethodKind.Unary}}};
}`

	moduleStarts := buildModuleStarts(bundle)
	messages := extractMessages(bundle, moduleStarts)
	enums := extractEnums(bundle, moduleStarts)
	services := extractServices(bundle, moduleStarts)

	if len(messages) != 3 {
		t.Fatalf("extracted %d messages, want 3", len(messages))
	}
	if len(messages[0].Fields) != 1 || messages[0].Fields[0].Name != "ad_id" {
		t.Fatalf("unexpected request fields: %#v", messages[0].Fields)
	}
	if len(enums) != 1 || enums[0].TypeName != "aiserver.v1.InAppAdPlacement" {
		t.Fatalf("unexpected enums: %#v", enums)
	}
	if len(services) != 1 || len(services[0].Methods) != 2 {
		t.Fatalf("unexpected services: %#v", services)
	}

	resolver := newTypeResolver(messages, enums, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	method := services[0].Methods[0]
	input, inputOK := resolver.ResolveTypeName(method.InputType, services[0].Pos, services[0].ModuleStart, services[0].Package, "message")
	output, outputOK := resolver.ResolveTypeName(method.OutputType, services[0].Pos, services[0].ModuleStart, services[0].Package, "message")
	if !inputOK || input != "aiserver.v1.HasSeenAdRequest" {
		t.Fatalf("resolved input to %q (ok=%v)", input, inputOK)
	}
	if !outputOK || output != "aiserver.v1.HasSeenAdResponse" {
		t.Fatalf("resolved output to %q (ok=%v)", output, outputOK)
	}
}

// TestAssignmentAliasResolvesStandardProtobufType 验证赋值别名解析标准协议类型。
func TestAssignmentAliasResolvesStandardProtobufType(t *testing.T) {
	const bundle = `
1:(e,t,n)=>{
  var Timestamp=class TimestampMessage extends Base{};
  Timestamp.typeName="google.protobuf.Timestamp",Timestamp.fields=n.proto3.util.newFieldList(()=>[]),ua=Timestamp;
  var Request=n.makeMessageType("aiserver.v1.Request",()=>[{no:1,name:"created_at",kind:"message",T:ua}]);
}`

	moduleStarts := buildModuleStarts(bundle)
	messages := extractMessages(bundle, moduleStarts)
	resolver := newTypeResolver(messages, nil, buildAliasIndex(bundle, moduleStarts), nil)

	typeName, ok := resolver.ResolveTypeName("ua", len(bundle)-1, moduleStartForPos(moduleStarts, len(bundle)-1), "aiserver.v1", "message")
	if !ok || typeName != "google.protobuf.Timestamp" {
		t.Fatalf("resolved ua to %q (ok=%v), want google.protobuf.Timestamp", typeName, ok)
	}
}

// TestDeclarationCoverageReportsUnparsedTypesAndIgnoresGoogleTypes 验证覆盖率忽略标准类型并报告遗漏。
func TestDeclarationCoverageReportsUnparsedTypesAndIgnoresGoogleTypes(t *testing.T) {
	const bundle = `
var Request=n.makeMessageType("aiserver.v1.Request",()=>[]);
var Missing=n.makeMessageType("aiserver.v1.Missing",()=>[]);
var Timestamp=n.makeMessageType("google.protobuf.Timestamp",()=>[]);
var Service={typeName:"aiserver.v1.TestService",methods:{}};
`
	messages := []Message{{TypeName: "aiserver.v1.Request"}}
	services := []Service{{TypeName: "aiserver.v1.TestService"}}

	declared, extracted, missing := declarationCoverage(bundle, messages, nil, services)
	if declared != 3 || extracted != 2 {
		t.Fatalf("coverage=%d/%d, want 2/3", extracted, declared)
	}
	if len(missing) != 1 || missing[0] != "aiserver.v1.Missing" {
		t.Fatalf("unexpected missing declarations: %#v", missing)
	}
}

// TestExtractServicesSupportsAnonymousDescriptors 验证匿名服务描述符可以提取。
func TestExtractServicesSupportsAnonymousDescriptors(t *testing.T) {
	const bundle = `services.push({typeName:"aiserver.v1.FileSyncService",methods:{sync:{name:"Sync",I:Request,O:Response,kind:n.MethodKind.Unary}}})`
	services := extractServices(bundle, nil)
	if len(services) != 1 || services[0].TypeName != "aiserver.v1.FileSyncService" {
		t.Fatalf("unexpected services: %#v", services)
	}
	if len(services[0].Methods) != 1 || services[0].Methods[0].Name != "Sync" {
		t.Fatalf("unexpected methods: %#v", services[0].Methods)
	}
}

// TestMergeMessagesPrefersPrimaryBundleAndKeepsSupplementalTypes 验证合并优先主 bundle 并保留补充类型。
func TestMergeMessagesPrefersPrimaryBundleAndKeepsSupplementalTypes(t *testing.T) {
	primary := Message{
		TypeName: "aiserver.v1.Shared",
		Fields:   []Field{{No: 1, Name: "primary", Kind: "scalar", T: 9}},
	}
	supplemental := Message{
		TypeName: "aiserver.v1.Shared",
		Fields:   []Field{{No: 1, Name: "supplemental", Kind: "scalar", T: 9}},
	}
	legacy := Message{TypeName: "aiserver.v1.LegacyOnly"}

	merged := mergeMessagesByTypeName([]Message{primary, supplemental, legacy})
	if len(merged) != 2 {
		t.Fatalf("merged %d messages, want 2", len(merged))
	}
	if merged[0].Fields[0].Name != "primary" {
		t.Fatalf("duplicate type did not preserve primary definition: %#v", merged[0])
	}
	if merged[1].TypeName != "aiserver.v1.LegacyOnly" {
		t.Fatalf("supplemental-only type missing: %#v", merged)
	}
}

// TestParseJSIntAndScientificNotationFieldAndEnumNumbers 验证科学计数法字段号与枚举号解析。
func TestParseJSIntAndScientificNotationFieldAndEnumNumbers(t *testing.T) {
	cases := []struct {
		raw  string
		want int
	}{
		{"0", 0},
		{"42", 42},
		{"-1", -1},
		{"1e3", 1000},
		{"1E3", 1000},
		{"1.5e3", 1500},
		{"-2e2", -200},
	}
	for _, tc := range cases {
		got, err := parseJSInt(tc.raw)
		if err != nil || got != tc.want {
			t.Fatalf("parseJSInt(%q) = (%d, %v), want (%d, nil)", tc.raw, got, err, tc.want)
		}
	}
	for _, bad := range []string{"", "1.5", "abc", "1e20"} {
		if _, err := parseJSInt(bad); err == nil {
			t.Fatalf("parseJSInt(%q) expected error, got nil", bad)
		}
	}

	field, err := parseFieldObject(`{no:1e3,name:"session_id",kind:"scalar",T:9,opt:!0}`)
	if err != nil {
		t.Fatalf("parseFieldObject scientific no: %v", err)
	}
	if field.No != 1000 || field.Name != "session_id" || !field.Opt {
		t.Fatalf("unexpected field: %#v", field)
	}

	const enumBundle = `
var Edition = n.makeEnum("aiserver.v1.Edition", [
  {no:0,name:"EDITION_UNKNOWN"},
  {no:999,name:"EDITION_PROTO3"},
  {no:1e3,name:"EDITION_2023"},
  {no:1001,name:"EDITION_2024"}
]);`
	enums := extractEnums(enumBundle, nil)
	if len(enums) != 1 || len(enums[0].Values) != 4 {
		t.Fatalf("unexpected enums: %#v", enums)
	}
	if enums[0].Values[2].No != 1000 || enums[0].Values[2].Name != "EDITION_2023" {
		t.Fatalf("expected 1e3 -> 1000 EDITION_2023, got %#v", enums[0].Values[2])
	}
}

// TestPlaceholderRegexDoesNotRejectRealUnknownFields 验证 placeholderRe 仅命中真实占位符，不误杀真实字段。
func TestPlaceholderRegexDoesNotRejectRealUnknownFields(t *testing.T) {
	shouldMatch := []string{
		"  string field_1 = 1;",
		"  optional bytes field_42 = 42;",
		"  string unknown = 1;",
		"  bytes unknown_1 = 2;",
		"  repeated string unknown_field_3 = 3;",
	}
	for _, line := range shouldMatch {
		if !placeholderRe.MatchString(line) {
			t.Errorf("expected placeholderRe to match %q", line)
		}
	}

	shouldNotMatch := []string{
		"  optional string unknown_tool_error_template = 5;",
		"  string unknown_error = 3;",
		"  bool field_presence = 2;",
	}
	for _, line := range shouldNotMatch {
		if placeholderRe.MatchString(line) {
			t.Errorf("expected placeholderRe NOT to match real field %q", line)
		}
	}
}

// TestParenthesizedMakeMessageTypeAndNewFieldList 验证括号包裹的工厂回调和 newFieldList 提取。
func TestParenthesizedMakeMessageTypeAndNewFieldList(t *testing.T) {
	const bundle = `
var Pos=Qe.makeMessageType("aiserver.v1.CursorPosition",(()=>[{no:1,name:"line",kind:"scalar",T:5},{no:2,name:"column",kind:"scalar",T:5}])),
    EmptyMsg=Qe.makeMessageType("aiserver.v1.EmptyWrap",([])),
    Ts=class TsClass extends Base{};
Ts.runtime=n.proto3,Ts.typeName="google.protobuf.Timestamp",Ts.fields=n.proto3.util.newFieldList((()=>[{no:1,name:"seconds",kind:"scalar",T:3},{no:2,name:"nanos",kind:"scalar",T:5}]));
var Raw=class RawClass{};
Raw.typeName="cursor.internal.RawBytesPreEncodedMessage",Raw.fields={list:()=>[]};
`
	messages := extractMessages(bundle, nil)
	if len(messages) != 4 {
		t.Fatalf("extracted %d messages, want 4: %#v", len(messages), messages)
	}
	byName := make(map[string]Message, len(messages))
	for _, msg := range messages {
		byName[msg.TypeName] = msg
	}
	if len(byName["aiserver.v1.CursorPosition"].Fields) != 2 {
		t.Fatalf("CursorPosition fields=%#v, want 2", byName["aiserver.v1.CursorPosition"].Fields)
	}
	if len(byName["google.protobuf.Timestamp"].Fields) != 2 {
		t.Fatalf("Timestamp fields=%#v, want 2", byName["google.protobuf.Timestamp"].Fields)
	}
	if _, ok := byName["cursor.internal.RawBytesPreEncodedMessage"]; !ok {
		t.Fatal("missing RawBytesPreEncodedMessage")
	}
}

// TestCompactDSLCompactEnumsAndWebpackArrayExports 验证紧凑 DSL、紧凑枚举与 Webpack 数组导出协同解析。
func TestCompactDSLCompactEnumsAndWebpackArrayExports(t *testing.T) {
	const bundle = `
{
100(t,e,r){
  "use strict";
  r.d(e,["Qd",0,SE,"Ge",()=>PE,"En",0,HM]);
  const p="aiserver.v1.";
  class B extends s.HL{static get runtime(){return(0,s.kU)(this,"runtime",n.proto3)}static $p(){return p}}
  var HM=(n.proto3,(0,s.QT)(n.proto3,p,"NetworkPolicy.DefaultAction",[[0,"UNSPECIFIED"],[1,"ALLOW"],[1e3,"DENY"]],1)),
      OS=Dc(n.proto3,p,"ClientOS",[[0,"CLIENT_OS_UNSPECIFIED"],[1,"CLIENT_OS_MACOS"]]);
  class SE extends B{static $(){return["BidiRequestId|1 request_id 9"]}}
  class PE extends B{static $(){return["MetricItem|1 value 1?|2 tags 9,9|3 action #0|4 os #1 =clientOs",HM,OS]}}
},
200(t,e,r){
  "use strict";
  var a=r(100);
  const h=(n.MethodKind.Unary,"aiserver.v1.");
  class wE extends s.HL{static get runtime(){return(0,s.kU)(this,"runtime",n.proto3)}static $p(){return h}}
  class dE extends s.HL{static get runtime(){return(0,s.kU)(this,"runtime",n.proto3)}static $p(){return"agent.v1."}}
  class JE extends wE{static $(){return["BidiAppendRequest|1 data 9|2 request_id #0|3 append_seqno 3|4 data_binary 12|5 items #1*",a.Qd,a.Ge]}}
  class BE extends wE{static $(){return["BidiAppendResponse"]}}
  class $M extends wE{static $(){return["WarmStreamUnifiedChatWithToolsResponse"]}}
  class AG extends dE{static $(){return["AgentChoice|1 by_id #0 choice|2 by_text 9 choice|3 metrics 9,#1",a.Qd,a.Ge]}}
  const BidiService={typeName:"aiserver.v1.BidiService",methods:{
    bidiAppend:{name:"BidiAppend",I:JE,O:BE,kind:n.MethodKind.Unary},
    warm:{name:"WarmStreamUnifiedChatWithTools",I:JE,O:$M,kind:n.MethodKind.Unary}
  }};
}
}`

	moduleStarts := buildModuleStarts(bundle)
	if len(moduleStarts) != 2 {
		t.Fatalf("moduleStarts=%d, want 2", len(moduleStarts))
	}

	messages := extractMessages(bundle, moduleStarts)
	enums := extractEnums(bundle, moduleStarts)
	services := extractServices(bundle, moduleStarts)

	if len(messages) != 6 {
		t.Fatalf("extracted %d messages, want 6: %#v", len(messages), messages)
	}
	if len(enums) != 2 {
		t.Fatalf("extracted %d enums, want 2: %#v", len(enums), enums)
	}
	if len(services) != 1 || len(services[0].Methods) != 2 {
		t.Fatalf("unexpected services: %#v", services)
	}

	// 验证紧凑枚举自动前缀与科学计数法枚举号。
	enumByName := make(map[string]Enum, len(enums))
	for _, en := range enums {
		enumByName[en.TypeName] = en
	}
	netEnum := enumByName["aiserver.v1.NetworkPolicy.DefaultAction"]
	if len(netEnum.Values) != 3 || netEnum.Values[0].Name != "DEFAULT_ACTION_UNSPECIFIED" || netEnum.Values[2].No != 1000 || netEnum.Values[2].Name != "DEFAULT_ACTION_DENY" {
		t.Fatalf("unexpected compact auto-prefixed enum: %#v", netEnum.Values)
	}
	osEnum := enumByName["aiserver.v1.ClientOS"]
	if len(osEnum.Values) != 2 || osEnum.Values[1].Name != "CLIENT_OS_MACOS" {
		t.Fatalf("unexpected compact full-name enum: %#v", osEnum.Values)
	}

	resolver := newTypeResolver(messages, enums, buildAliasIndex(bundle, moduleStarts), buildWebpackExportAliasIndex(bundle, moduleStarts))
	resolver.moduleImports = buildModuleImportIndex(bundle, moduleStarts)
	normalizeTypeReferences(messages, services, resolver)

	msgByName := make(map[string]Message, len(messages))
	for _, msg := range messages {
		msgByName[msg.TypeName] = msg
	}

	bidiReq := msgByName["aiserver.v1.BidiAppendRequest"]
	if len(bidiReq.Fields) != 5 {
		t.Fatalf("BidiAppendRequest fields=%#v, want 5", bidiReq.Fields)
	}
	if bidiReq.Fields[1].Kind != "message" || bidiReq.Fields[1].T != "aiserver.v1.BidiRequestId" {
		t.Fatalf("BidiAppendRequest.request_id = %#v, want message aiserver.v1.BidiRequestId", bidiReq.Fields[1])
	}
	if !bidiReq.Fields[4].Repeated || bidiReq.Fields[4].T != "aiserver.v1.MetricItem" {
		t.Fatalf("BidiAppendRequest.items = %#v, want repeated aiserver.v1.MetricItem", bidiReq.Fields[4])
	}

	metric := msgByName["aiserver.v1.MetricItem"]
	if !metric.Fields[0].Opt || metric.Fields[1].Kind != "map" || metric.Fields[1].MapKey != 9 || metric.Fields[1].MapValueT != 9 {
		t.Fatalf("unexpected MetricItem scalar/map fields: %#v", metric.Fields)
	}
	if metric.Fields[2].Kind != "enum" || metric.Fields[2].T != "aiserver.v1.NetworkPolicy.DefaultAction" {
		t.Fatalf("MetricItem.action = %#v, want enum aiserver.v1.NetworkPolicy.DefaultAction", metric.Fields[2])
	}
	if metric.Fields[3].Name != "os" || metric.Fields[3].Kind != "enum" || metric.Fields[3].T != "aiserver.v1.ClientOS" {
		t.Fatalf("MetricItem.os = %#v, want enum aiserver.v1.ClientOS", metric.Fields[3])
	}

	choice := msgByName["agent.v1.AgentChoice"]
	if choice.Fields[0].Oneof != "choice" || choice.Fields[0].T != "aiserver.v1.BidiRequestId" {
		t.Fatalf("AgentChoice.by_id = %#v, want oneof choice aiserver.v1.BidiRequestId", choice.Fields[0])
	}
	if choice.Fields[2].Kind != "map" || choice.Fields[2].MapValueKind != "message" || choice.Fields[2].MapValueT != "aiserver.v1.MetricItem" {
		t.Fatalf("AgentChoice.metrics = %#v, want map<9, aiserver.v1.MetricItem>", choice.Fields[2])
	}

	// 验证 $M 已被完整解析为 WarmStreamUnifiedChatWithToolsResponse。
	if services[0].Methods[1].OutputType != "aiserver.v1.WarmStreamUnifiedChatWithToolsResponse" {
		t.Fatalf("WarmStreamUnifiedChatWithTools output = %q, want aiserver.v1.WarmStreamUnifiedChatWithToolsResponse", services[0].Methods[1].OutputType)
	}

	// 覆盖率检查应覆盖全部紧凑声明且无遗漏。
	declared, extracted, missing := declarationCoverage(bundle, messages, enums, services)
	if len(missing) != 0 || declared != extracted {
		t.Fatalf("declarationCoverage=%d/%d missing=%#v", extracted, declared, missing)
	}
}

// TestPackageFilterAndCrossPackageInlining 验证 -packages 过滤输出文件同时保留跨包依赖内联与 protoparse 通过。
func TestPackageFilterAndCrossPackageInlining(t *testing.T) {
	const bundle = `
{
10(t,e,r){
  "use strict";
  r.d(e,["PS",0,PodStatus,"SS",0,SnapState]);
  const p="anyrun.v1.";
  class B extends s.HL{static get runtime(){return(0,s.kU)(this,"runtime",n.proto3)}static $p(){return p}}
  var SnapState=(0,s.QT)(n.proto3,p,"SnapshotState",[[0,"UNSPECIFIED"],[1,"READY"]],1);
  class PodStatus extends B{static $(){return["PodStatus|1 id 9|2 state #0",SnapState]}}
},
20(t,e,r){
  "use strict";
  var any=r(10);
  const p="aiserver.v1.";
  class B extends s.HL{static get runtime(){return(0,s.kU)(this,"runtime",n.proto3)}static $p(){return p}}
  class Req extends B{static $(){return["BidiAppendRequest|1 data 9|2 request_id #0|3 append_seqno 3|4 data_binary 12|5 pod #1|6 unknown_tool_error_template 9?",Bid,any.PS]}}
  class Bid extends B{static $(){return["BidiRequestId|1 request_id 9"]}}
  class Res extends B{static $(){return["BidiAppendResponse"]}}
  class $M extends B{static $(){return["WarmStreamUnifiedChatWithToolsResponse"]}}
  const Svc={typeName:"aiserver.v1.BidiService",methods:{
    append:{name:"BidiAppend",I:Req,O:Res,kind:n.MethodKind.Unary},
    warm:{name:"Warm",I:Req,O:$M,kind:n.MethodKind.Unary}
  }};
},
30(t,e,r){
  "use strict";
  const p="origin.v1.";
  class B extends s.HL{static get runtime(){return(0,s.kU)(this,"runtime",n.proto3)}static $p(){return p}}
  class Unused extends B{static $(){return["UnusedOriginMessage|1 id 9"]}}
}
}`

	tmpDir := t.TempDir()
	bundlePath := filepath.Join(tmpDir, "bundle.js")
	outDir := filepath.Join(tmpDir, "out")
	if err := os.WriteFile(bundlePath, []byte(bundle), 0644); err != nil {
		t.Fatalf("write temp bundle: %v", err)
	}

	allowed := parsePackageFilter("agent.v1, aiserver.v1")
	if len(allowed) != 2 || !allowed["agent.v1"] || !allowed["aiserver.v1"] {
		t.Fatalf("unexpected parsePackageFilter result: %#v", allowed)
	}
	if parsePackageFilter(" , ") != nil {
		t.Fatal("expected nil for empty package filter")
	}

	ExtractProtosFromFiles([]string{bundlePath}, outDir, allowed)

	entries, err := os.ReadDir(outDir)
	if err != nil {
		t.Fatalf("read output dir: %v", err)
	}
	if len(entries) != 1 || entries[0].Name() != "aiserver_v1.proto" {
		var names []string
		for _, entry := range entries {
			names = append(names, entry.Name())
		}
		t.Fatalf("generated files = %v, want only [aiserver_v1.proto]", names)
	}

	contentBytes, err := os.ReadFile(filepath.Join(outDir, "aiserver_v1.proto"))
	if err != nil {
		t.Fatalf("read aiserver_v1.proto: %v", err)
	}
	content := string(contentBytes)
	for _, want := range []string{
		"message BidiAppendRequest",
		"string data = 1;",
		"BidiRequestId request_id = 2;",
		"int64 append_seqno = 3;",
		"bytes data_binary = 4;",
		"PodStatus pod = 5;",
		"optional string unknown_tool_error_template = 6;",
		"message BidiAppendResponse",
		"message PodStatus",
		"enum SnapshotState",
		"SNAPSHOT_STATE_READY = 1;",
		"rpc Warm(BidiAppendRequest) returns (WarmStreamUnifiedChatWithToolsResponse) {}",
	} {
		if !strings.Contains(content, want) {
			t.Errorf("aiserver_v1.proto missing %q\n%s", want, content)
		}
	}
	for _, line := range strings.Split(content, "\n") {
		trimmed := strings.TrimSpace(line)
		if strings.HasPrefix(trimmed, "//") {
			continue
		}
		if strings.Contains(trimmed, "$M") {
			t.Errorf("aiserver_v1.proto leaked obfuscated symbol $M in non-comment line: %s", trimmed)
		}
	}
}

// TestDeclarationCoverageReportsMissingCompactDeclarations 验证覆盖率能检出未提取的紧凑 DSL 与紧凑枚举。
func TestDeclarationCoverageReportsMissingCompactDeclarations(t *testing.T) {
	const bundle = `
class Extracted extends Base{static $(){return["ExtractedMsg|1 id 9"]}}
class Missed extends UnknownBase{static $(){return["MissedMsg|1 id 9"]}}
var MissedEnum=(0,s.QT)(n.proto3,missingPkg,"MissedEnum",[[0,"UNSPECIFIED"]],1);
`
	messages := []Message{{TypeName: "aiserver.v1.ExtractedMsg", ShortName: "ExtractedMsg"}}
	declared, extracted, missing := declarationCoverage(bundle, messages, nil, nil)
	if declared != 3 || extracted != 1 {
		t.Fatalf("coverage=%d/%d, want 1/3 (missing=%v)", extracted, declared, missing)
	}
	if len(missing) != 2 || missing[0] != "compact-enum:MissedEnum" || missing[1] != "compact:MissedMsg" {
		t.Fatalf("unexpected missing compact declarations: %#v", missing)
	}
}
