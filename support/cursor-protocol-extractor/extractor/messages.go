// messages.go 解析消息声明、字段数组和字段类型信息。
package main

import (
	"errors"
	"fmt"
	"regexp"
	"strconv"
	"strings"
)

// extractMessages 从多种 bundle 语法中提取消息声明。
func extractMessages(text string, moduleStarts []int) []Message {
	var messages []Message
	messageExists := func(typeName, varName string) bool {
		for _, existing := range messages {
			if existing.TypeName == typeName && existing.VarName == varName {
				return true
			}
		}
		return false
	}

	// 形式一：变量引用继承基类并在类体中声明 typeName 和 fields。
	// 先找所有 "变量名 = class 内部类名" 定义
	// JS 变量名可以包含 $ 符号，如 B$e, qg 等
	// 需要同时捕获外部变量名和内部类名，因为字段引用可能用任一个
	classDefRe := regexp.MustCompile(`([\w$]+)\s*=\s*class\s+([\w$]+)\s+extends\s+[\w$.]+\s*\{`)
	classMatches := classDefRe.FindAllStringSubmatchIndex(text, -1)

	// 从任意包的 this.typeName 字段读取完整类型名。
	typeNameRe := regexp.MustCompile(`this\.typeName\s*=\s*"([\w.]+)"`)

	// 从 this.fields 的 newFieldList 回调读取字段数组（兼容括号包裹的 (()=>[...])）。
	fieldsRe := regexp.MustCompile(`this\.fields\s*=\s*\w+(?:\.proto3)?\.util\.newFieldList\s*\(\s*(?:\(\s*)?\(\s*\)\s*=>\s*\[`)

	for _, classMatch := range classMatches {
		varName := text[classMatch[2]:classMatch[3]]
		internalName := text[classMatch[4]:classMatch[5]]
		classStart := classMatch[0]

		// 找到类的结束位置（匹配大括号）
		classEnd := findClassEnd(text, classMatch[1]-1)
		if classEnd == -1 {
			continue
		}

		classBody := text[classStart:classEnd]

		// 在类体内查找 typeName
		typeMatch := typeNameRe.FindStringSubmatch(classBody)
		if typeMatch == nil {
			continue
		}
		typeName := typeMatch[1]

		// 在类体内查找 fields
		fieldsMatch := fieldsRe.FindStringIndex(classBody)
		if fieldsMatch == nil {
			continue
		}

		// 找到 fields 数组的开始位置
		bracketPos := classStart + fieldsMatch[1] - 1
		fields := extractFieldArray(text, bracketPos)

		pkg, shortName := parseTypeName(typeName)
		msg := Message{
			TypeName:     typeName,
			VarName:      varName,
			InternalName: internalName,
			Fields:       fields,
			Package:      pkg,
			ShortName:    shortName,
			Pos:          classStart,
			ModuleStart:  moduleStartForPos(moduleStarts, classStart),
		}
		messages = append(messages, msg)
	}

	// 形式二：匹配转译或压缩 bundle 中连续赋值的消息声明（兼容括号包裹的 (()=>[...])）。
	// 例如 i.runtime=n.proto3,i.typeName="agent.v1.McpArgs",i.fields=n.proto3.util.newFieldList(()=>[{...}])
	// 以及内部包装类 JMa.typeName="cursor.internal.RawBytesPreEncodedMessage",JMa.fields={list:()=>[]}。
	assignmentRe := regexp.MustCompile(`([\w$]+)\.typeName\s*=\s*["']([\w.]+)["']\s*,\s*[\w$]+\.fields\s*=\s*(?:\w+(?:\.\w+)*\.util\.newFieldList\s*\(\s*(?:\(\s*)?\(\s*\)\s*=>\s*\[|\{\s*list\s*:\s*\(\s*\)\s*=>\s*\[)`)
	assignmentMatches := assignmentRe.FindAllStringSubmatchIndex(text, -1)
	for _, m := range assignmentMatches {
		varName := text[m[2]:m[3]]
		typeName := text[m[4]:m[5]]

		// 跳过已经由类体形式提取的重复消息。
		if messageExists(typeName, varName) {
			continue
		}

		// 正则停在左方括号之前，从匹配尾部定位数组起点。
		start := m[1] - 1
		if start < 0 || start >= len(text) || text[start] != '[' {
			continue
		}
		fields := extractFieldArray(text, start)

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:     typeName,
			VarName:      varName,
			InternalName: "",
			Fields:       fields,
			Package:      pkg,
			ShortName:    shortName,
			Pos:          m[0],
			ModuleStart:  moduleStartForPos(moduleStarts, m[0]),
		})
	}

	// 形式三：匹配现代 @bufbuild/protobuf 工厂调用（兼容括号包裹的 (()=>[...])）。
	// 例如 Req=A.makeMessageType("aiserver.v1.HasSeenAdRequest",()=>[{...}])
	// 或 Req=A.makeMessageType("aiserver.v1.HasSeenAdRequest",(()=>[{...}]))。
	messageFactoryRe := regexp.MustCompile(`([\w$]+)\s*=\s*[\w$.]+\.makeMessageType\s*\(\s*["']([\w.]+)["']\s*,\s*(?:\(\s*)?\(\s*\)\s*=>\s*\[`)
	factoryMatches := messageFactoryRe.FindAllStringSubmatchIndex(text, -1)
	for _, m := range factoryMatches {
		varName := text[m[2]:m[3]]
		typeName := text[m[4]:m[5]]
		if messageExists(typeName, varName) {
			continue
		}

		bracketStart := m[1] - 1
		if bracketStart < 0 || bracketStart >= len(text) || text[bracketStart] != '[' {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:    typeName,
			VarName:     varName,
			Fields:      extractFieldArray(text, bracketStart),
			Package:     pkg,
			ShortName:   shortName,
			Pos:         m[0],
			ModuleStart: moduleStartForPos(moduleStarts, m[0]),
		})
	}

	// 空消息直接传字段数组，不使用延迟回调。
	// 例如 Res=A.makeMessageType("aiserver.v1.MarkAdAsSeenResponse",[])。
	emptyMessageFactoryRe := regexp.MustCompile(`([\w$]+)\s*=\s*[\w$.]+\.makeMessageType\s*\(\s*["']([\w.]+)["']\s*,\s*(?:\(\s*)?\[`)
	emptyFactoryMatches := emptyMessageFactoryRe.FindAllStringSubmatchIndex(text, -1)
	for _, m := range emptyFactoryMatches {
		varName := text[m[2]:m[3]]
		typeName := text[m[4]:m[5]]
		if messageExists(typeName, varName) {
			continue
		}

		bracketStart := m[1] - 1
		if bracketStart < 0 || bracketStart >= len(text) || text[bracketStart] != '[' {
			continue
		}

		pkg, shortName := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:    typeName,
			VarName:     varName,
			Fields:      extractFieldArray(text, bracketStart),
			Package:     pkg,
			ShortName:   shortName,
			Pos:         m[0],
			ModuleStart: moduleStartForPos(moduleStarts, m[0]),
		})
	}

	// 形式四：匹配扩展 bundle 的紧凑 DSL 消息声明（static $p() 基类 + static $() 描述符）。
	for _, msg := range extractCompactDSLMessages(text, moduleStarts) {
		if messageExists(msg.TypeName, msg.VarName) {
			continue
		}
		messages = append(messages, msg)
	}

	return messages
}

// prefixBinding 记录某个模块内字符串前缀或基类绑定的源码位置。
type prefixBinding struct {
	pos    int
	prefix string
}

// packagePrefixIndex 按模块和变量名索引包前缀绑定（如 const i="aiserver.v1."）。
type packagePrefixIndex map[int]map[string][]prefixBinding

// buildPackagePrefixIndex 收集 bundle 中所有包前缀常量绑定。
func buildPackagePrefixIndex(text string, moduleStarts []int) packagePrefixIndex {
	matches := packagePrefixVarRe.FindAllStringSubmatchIndex(text, -1)
	if len(matches) == 0 {
		return nil
	}
	index := make(packagePrefixIndex)
	for _, match := range matches {
		varName := text[match[2]:match[3]]
		prefix := text[match[4]:match[5]]
		moduleStart := moduleStartForPos(moduleStarts, match[0])
		if index[moduleStart] == nil {
			index[moduleStart] = make(map[string][]prefixBinding)
		}
		index[moduleStart][varName] = append(index[moduleStart][varName], prefixBinding{
			pos:    match[0],
			prefix: prefix,
		})
	}
	return index
}

// resolvePrefixBinding 在指定模块内查找最近的前置绑定，找不到时回退到模块 0。
func resolvePrefixBinding(index packagePrefixIndex, moduleStart int, pos int, name string) (string, bool) {
	if len(index) == 0 || name == "" {
		return "", false
	}
	lookup := func(mod int) (string, bool) {
		bindings := index[mod][name]
		if len(bindings) == 0 {
			return "", false
		}
		for i := len(bindings) - 1; i >= 0; i-- {
			if bindings[i].pos < pos {
				return bindings[i].prefix, true
			}
		}
		return "", false
	}
	if prefix, ok := lookup(moduleStart); ok {
		return prefix, true
	}
	if moduleStart != 0 {
		if prefix, ok := lookup(0); ok {
			return prefix, true
		}
	}
	return "", false
}

// extractCompactDSLMessages 提取使用 static $p() + static $() 紧凑 DSL 定义的消息。
func extractCompactDSLMessages(text string, moduleStarts []int) []Message {
	baseMatches := compactBaseClassRe.FindAllStringSubmatchIndex(text, -1)
	if len(baseMatches) == 0 {
		return nil
	}

	pkgVars := buildPackagePrefixIndex(text, moduleStarts)
	baseIndex := make(packagePrefixIndex)
	for _, match := range baseMatches {
		baseName := text[match[2]:match[3]]
		moduleStart := moduleStartForPos(moduleStarts, match[0])
		var prefix string
		if match[6] >= 0 {
			prefix = text[match[6]:match[7]]
		} else if match[4] >= 0 {
			var ok bool
			prefix, ok = resolvePrefixBinding(pkgVars, moduleStart, match[0], text[match[4]:match[5]])
			if !ok {
				continue
			}
		}
		if prefix == "" {
			continue
		}
		if baseIndex[moduleStart] == nil {
			baseIndex[moduleStart] = make(map[string][]prefixBinding)
		}
		baseIndex[moduleStart][baseName] = append(baseIndex[moduleStart][baseName], prefixBinding{
			pos:    match[0],
			prefix: prefix,
		})
	}
	if len(baseIndex) == 0 {
		return nil
	}

	compactClassRe := regexp.MustCompile(`(?:([\w$]+)\s*=\s*)?class\s+([\w$]+)\s+extends\s+([\w$.]+)\s*\{`)
	compactDollarRe := regexp.MustCompile(`static\s+\$\s*\(\s*\)\s*\{\s*return\s*\[`)

	var messages []Message
	for _, match := range compactClassRe.FindAllStringSubmatchIndex(text, -1) {
		classStart := match[0]
		moduleStart := moduleStartForPos(moduleStarts, classStart)
		baseName := text[match[6]:match[7]]
		pkgPrefix, ok := resolvePrefixBinding(baseIndex, moduleStart, classStart, baseName)
		if !ok {
			continue
		}

		classEnd := findMatchingDelimiter(text, match[1]-1, '{', '}')
		if classEnd == -1 {
			continue
		}
		classBody := text[classStart:classEnd]
		dollarMatch := compactDollarRe.FindStringIndex(classBody)
		if dollarMatch == nil {
			continue
		}

		bracketStart := classStart + dollarMatch[1] - 1
		bracketEnd := findMatchingDelimiter(text, bracketStart, '[', ']')
		if bracketEnd == -1 {
			continue
		}

		elements := splitTopLevelElements(text[bracketStart+1 : bracketEnd-1])
		if len(elements) == 0 {
			continue
		}
		descriptor, ok := unquoteJSString(elements[0])
		if !ok || descriptor == "" {
			continue
		}
		refs := make([]string, 0, len(elements)-1)
		for _, elem := range elements[1:] {
			refs = append(refs, strings.TrimSpace(elem))
		}

		parts := strings.Split(descriptor, "|")
		shortName := strings.TrimSpace(parts[0])
		if shortName == "" {
			continue
		}
		typeName := pkgPrefix + shortName
		fields := parseCompactDSLFields(parts[1:], refs)

		internalName := text[match[4]:match[5]]
		varName := internalName
		if match[2] >= 0 {
			varName = text[match[2]:match[3]]
		}

		pkg, parsedShort := parseTypeName(typeName)
		messages = append(messages, Message{
			TypeName:     typeName,
			VarName:      varName,
			InternalName: internalName,
			Fields:       fields,
			Package:      pkg,
			ShortName:    parsedShort,
			Pos:          classStart,
			ModuleStart:  moduleStart,
		})
	}

	return messages
}

// parseCompactDSLFields 解析紧凑 DSL 字符串中的各字段定义。
func parseCompactDSLFields(specs []string, refs []string) []Field {
	if len(specs) == 0 {
		return nil
	}
	fields := make([]Field, 0, len(specs))
	for _, spec := range specs {
		field, err := parseCompactDSLField(spec, refs)
		if err != nil {
			activeDiagnostics.addSkippedField(spec, err)
			continue
		}
		activeDiagnostics.addParsedField()
		fields = append(fields, *field)
	}
	return fields
}

// parseCompactDSLField 解析单条紧凑 DSL 字段，如 "2 request_id #0" 或 "1 metrics 9,#0"。
func parseCompactDSLField(spec string, refs []string) (*Field, error) {
	tokens := strings.Split(strings.TrimSpace(spec), " ")
	if len(tokens) > 0 && strings.HasPrefix(tokens[len(tokens)-1], "=") {
		tokens = tokens[:len(tokens)-1]
	}
	if len(tokens) < 3 {
		return nil, fmt.Errorf("malformed compact field spec: %q", spec)
	}

	no, err := parseJSInt(tokens[0])
	if err != nil {
		return nil, fmt.Errorf("invalid compact field no %q: %w", tokens[0], err)
	}
	name := strings.TrimSpace(tokens[1])
	if !fieldNameRe.MatchString(name) {
		return nil, fmt.Errorf("invalid compact field name: %s", name)
	}

	typeSpec := tokens[2]
	modifier := ""
	if len(tokens) >= 4 {
		modifier = tokens[3]
	}
	if strings.HasSuffix(typeSpec, "?") {
		modifier = "?"
		typeSpec = strings.TrimSuffix(typeSpec, "?")
	} else if strings.HasSuffix(typeSpec, "*") {
		modifier = "*"
		typeSpec = strings.TrimSuffix(typeSpec, "*")
	}

	parseTypeToken := func(token string) (string, any, error) {
		if strings.HasPrefix(token, "#") {
			idx, idxErr := parseJSInt(token[1:])
			if idxErr != nil || idx < 0 || idx >= len(refs) {
				return "", nil, fmt.Errorf("compact ref out of range: %q (refs=%d)", token, len(refs))
			}
			ref := strings.TrimSpace(refs[idx])
			if ref == "" {
				return "", nil, fmt.Errorf("empty compact ref at %q", token)
			}
			return "ref", ref, nil
		}
		scalarNo, scalarErr := parseJSInt(token)
		if scalarErr != nil {
			return "", nil, fmt.Errorf("invalid compact scalar type %q: %w", token, scalarErr)
		}
		return "scalar", scalarNo, nil
	}

	field := &Field{
		No:   no,
		Name: name,
	}

	if commaIdx := strings.IndexByte(typeSpec, ','); commaIdx >= 0 {
		keyNo, keyErr := parseJSInt(typeSpec[:commaIdx])
		if keyErr != nil {
			return nil, fmt.Errorf("invalid compact map key %q: %w", typeSpec[:commaIdx], keyErr)
		}
		valKind, valT, valErr := parseTypeToken(typeSpec[commaIdx+1:])
		if valErr != nil {
			return nil, valErr
		}
		field.Kind = "map"
		field.MapKey = keyNo
		field.MapValueKind = valKind
		field.MapValueT = valT
		return field, nil
	}

	kind, tVal, typeErr := parseTypeToken(typeSpec)
	if typeErr != nil {
		return nil, typeErr
	}
	field.Kind = kind
	field.T = tVal

	switch modifier {
	case "":
	case "?":
		field.Opt = true
	case "*":
		field.Repeated = true
	default:
		if oneofNameRe.MatchString(modifier) {
			field.Oneof = modifier
		}
	}

	return field, nil
}

// findMatchingDelimiter 查找配对分隔符（如 {}、[]），自动跳过 JS 字符串字面量。
func findMatchingDelimiter(text string, openPos int, openChar, closeChar byte) int {
	if openPos < 0 || openPos >= len(text) || text[openPos] != openChar {
		return -1
	}
	depth := 0
	var quote byte
	escaped := false
	for i := openPos; i < len(text); i++ {
		ch := text[i]
		if quote != 0 {
			if escaped {
				escaped = false
			} else if ch == '\\' {
				escaped = true
			} else if ch == quote {
				quote = 0
			}
			continue
		}
		if ch == '"' || ch == '\'' || ch == '`' {
			quote = ch
			continue
		}
		if ch == openChar {
			depth++
		} else if ch == closeChar {
			depth--
			if depth == 0 {
				return i + 1
			}
		}
	}
	return -1
}

// splitTopLevelElements 按顶层逗号拆分 JS 数组/参数片段，保留嵌套结构与字符串完整。
func splitTopLevelElements(body string) []string {
	var elements []string
	var quote byte
	escaped := false
	depth := 0
	start := 0

	for i := 0; i < len(body); i++ {
		ch := body[i]
		if quote != 0 {
			if escaped {
				escaped = false
			} else if ch == '\\' {
				escaped = true
			} else if ch == quote {
				quote = 0
			}
			continue
		}
		switch ch {
		case '"', '\'', '`':
			quote = ch
		case '(', '[', '{':
			depth++
		case ')', ']', '}':
			if depth > 0 {
				depth--
			}
		case ',':
			if depth == 0 {
				elements = append(elements, strings.TrimSpace(body[start:i]))
				start = i + 1
			}
		}
	}
	if tail := strings.TrimSpace(body[start:]); tail != "" {
		elements = append(elements, tail)
	}
	return elements
}

// unquoteJSString 解析单引号或双引号 JS 字符串字面量。
func unquoteJSString(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if len(trimmed) < 2 {
		return "", false
	}
	quote := trimmed[0]
	if (quote != '"' && quote != '\'') || trimmed[len(trimmed)-1] != quote {
		return "", false
	}
	if quote == '"' {
		if unquoted, err := strconv.Unquote(trimmed); err == nil {
			return unquoted, true
		}
	}
	inner := trimmed[1 : len(trimmed)-1]
	if !strings.ContainsRune(inner, '\\') {
		return inner, true
	}
	var b strings.Builder
	b.Grow(len(inner))
	for i := 0; i < len(inner); i++ {
		if inner[i] == '\\' && i+1 < len(inner) {
			i++
			b.WriteByte(inner[i])
			continue
		}
		b.WriteByte(inner[i])
	}
	return b.String(), true
}

// findClassEnd 查找类定义的配对右花括号。
func findClassEnd(text string, openBrace int) int {
	depth := 0
	for i := openBrace; i < len(text); i++ {
		if text[i] == '{' {
			depth++
		} else if text[i] == '}' {
			depth--
			if depth == 0 {
				return i + 1
			}
		}
	}
	return -1
}

// extractFieldArray 从左方括号位置解析完整字段数组。
func extractFieldArray(text string, start int) []Field {
	// 查找字段数组的配对右方括号。
	depth := 0
	end := start
	for i := start; i < len(text); i++ {
		if text[i] == '[' {
			depth++
		} else if text[i] == ']' {
			depth--
			if depth == 0 {
				end = i + 1
				break
			}
		}
	}

	arrayText := text[start:end]

	// 按每个花括号块解析独立字段对象。
	var fields []Field

	// 依次查找字段对象。
	fieldObjects := extractFieldObjects(arrayText)

	for _, fieldObj := range fieldObjects {
		field, parseErr := parseFieldObject(fieldObj)
		if parseErr != nil {
			activeDiagnostics.addSkippedField(fieldObj, parseErr)
			continue
		}
		activeDiagnostics.addParsedField()
		fields = append(fields, *field)
	}

	return fields
}

// extractFieldObjects 从数组文本中提取独立字段对象。
func extractFieldObjects(arrayText string) []string {
	var objects []string
	depth := 0
	start := -1

	for i := 0; i < len(arrayText); i++ {
		if arrayText[i] == '{' {
			if depth == 0 {
				start = i
			}
			depth++
		} else if arrayText[i] == '}' {
			depth--
			if depth == 0 && start >= 0 {
				objects = append(objects, arrayText[start:i+1])
				start = -1
			}
		}
	}

	return objects
}

// parseFieldObject 解析包含编号、名称、类型和修饰符的单个字段对象。
func parseFieldObject(obj string) (*Field, error) {
	// 提取字段编号（支持科学计数法如 1e3）。
	noMatch := noRe.FindStringSubmatch(obj)
	if noMatch == nil {
		return nil, errors.New("missing field no")
	}
	no, err := parseJSInt(noMatch[1])
	if err != nil {
		return nil, fmt.Errorf("invalid field no %q: %w", noMatch[1], err)
	}

	// 提取字段名称。
	nameMatch := nameRe.FindStringSubmatch(obj)
	if nameMatch == nil {
		return nil, errors.New("missing field name")
	}
	name := strings.TrimSpace(nameMatch[1])
	if !fieldNameRe.MatchString(name) {
		return nil, fmt.Errorf("invalid field name: %s", name)
	}

	// 提取字段类别。
	kindMatch := kindRe.FindStringSubmatch(obj)
	if kindMatch == nil {
		return nil, errors.New("missing field kind")
	}
	kind := strings.TrimSpace(kindMatch[1])

	field := &Field{
		No:   no,
		Name: name,
		Kind: kind,
	}

	// 类型 T 可以是标量编号、变量名或 getEnumType 枚举调用。

	// 枚举优先匹配 getEnumType 调用。
	if enumMatch := enumTypeRe.FindStringSubmatch(obj); enumMatch != nil {
		field.T = enumMatch[1]
	} else {
		// 其余类型匹配普通 T 属性值。
		if tMatch := tRe.FindStringSubmatch(obj); tMatch != nil {
			if t, err := strconv.Atoi(tMatch[1]); err == nil {
				field.T = t
			} else {
				field.T = tMatch[1]
			}
		} else if shorthandTRe.MatchString(obj) {
			field.T = "T"
		}
	}

	// 仅在当前字段对象内检查 oneof 分组。
	if oneofMatch := oneofRe.FindStringSubmatch(obj); oneofMatch != nil {
		candidate := strings.TrimSpace(oneofMatch[1])
		if oneofNameRe.MatchString(candidate) {
			field.Oneof = candidate
		}
	}

	// 仅在当前字段对象内检查 repeated；压缩 JS 中 !0 表示真。
	if repeatedRe.MatchString(obj) {
		field.Repeated = true
	}

	// 仅在当前字段对象内检查 optional。
	if optRe.MatchString(obj) {
		field.Opt = true
	}

	// map 字段通过 K 键类型和 V 值描述共同表示。
	if field.Kind == "map" {
		// 提取 map 键类型。
		if keyMatch := keyRe.FindStringSubmatch(obj); keyMatch != nil {
			if k, err := parseJSInt(keyMatch[1]); err == nil {
				field.MapKey = k
			}
		}

		// 提取 map 值类型，兼容属性顺序变化。
		if valueMatch := mapValueRe.FindStringSubmatch(obj); valueMatch != nil {
			valueObj := valueMatch[1]
			if kindMatch := mapValueKRe.FindStringSubmatch(valueObj); kindMatch != nil {
				field.MapValueKind = kindMatch[1]
			}
			if tMatch := mapValueTRe.FindStringSubmatch(valueObj); tMatch != nil {
				if t, err := strconv.Atoi(tMatch[1]); err == nil {
					field.MapValueT = t
				} else {
					field.MapValueT = tMatch[1]
				}
			}
		}
	}

	return field, nil
}
