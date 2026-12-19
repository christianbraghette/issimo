
local function check_error(message, f, ...)
    local ok, err = pcall(f, ...)
    assert(not ok and tostring(err):find(message, 1, true), tostring(err))
end

local text = "aè€😀" -- 1, 2, 3, and 4 bytes
local codes = { 97, 0xe8, 0x20ac, 0x1f600 }

-- char
do
    assert(utf8.char() == "" and utf8.char(table.unpack(codes)) == text)
    assert(utf8.char(0, 0x7f, 0x80, 0x7ff, 0x800, 0xffff, 0x10000, 0x10ffff) ==
        "\0\x7f\xc2\x80\xdf\xbf\xe0\xa0\x80\xef\xbf\xbf\xf0\x90\x80\x80\xf4\x8f\xbf\xbf")
    assert(utf8.char(0x1fffff, 0x200000) == "\xf7\xbf\xbf\xbf\xf8\x88\x80\x80\x80")
    assert(utf8.char(0x3ffffff, 0x4000000) == "\xfb\xbf\xbf\xbf\xbf\xfc\x84\x80\x80\x80\x80")
    assert(utf8.char(0x7fffffff) == "\xfd\xbf\xbf\xbf\xbf\xbf" and utf8.char("97") == "a")
    check_error("value out of range", utf8.char, 1, -1)
    check_error("number expected", utf8.char, {})
end

-- len
do
    assert(utf8.len("") == 0 and utf8.len(text) == 4 and #text == 10)
    assert(utf8.len(text, 2) == 3 and utf8.len(text, -4) == 1 and utf8.len(text, 2, 4) == 2)
    assert(utf8.len(text, 11) == 0 and utf8.len(text, 5, 1) == 0 and utf8.len("abc", 1, 0) == 0)
    local function invalid(s, expected, lax)
        local len, position = utf8.len(s, 1, -1, lax)
        assert(len == nil and position == expected)
    end
    invalid(text:sub(2 + 1), 1)
    invalid("ab\xff", 3)
    invalid("ab\xe2\x82", 3)      -- incomplete
    invalid("\xc0\x80", 1)        -- could be shorter
    invalid("\xe0\x80\x80", 1)
    invalid("\xc1\xbf", 1, true)
    invalid("\xfe\xbf\xbf\xbf\xbf\xbf\xbf", 1, true)
    invalid("\xed\xa0\x80", 1)    -- surrogate
    invalid("\xf4\x90\x80\x80", 1) -- larger than Unicode
    assert(utf8.len("\xed\xa0\x80\xf4\x90\x80\x80\xfd\xbf\xbf\xbf\xbf\xbf", 1, -1, true) == 3)
    check_error("initial position out of bounds", utf8.len, "abc", 5)
    check_error("initial position out of bounds", utf8.len, "abc", 0)
    check_error("initial position out of bounds", utf8.len, "abc", -4)
    check_error("final position out of bounds", utf8.len, "abc", 1, 4)
end

-- codepoint
do
    local result = { utf8.codepoint(text, 1, -1) }
    assert(#result == 4)
    for i, code in ipairs(codes) do
        assert(result[i] == code)
    end
    assert(utf8.codepoint(text) == 97 and utf8.codepoint(text, 4) == 0x20ac)
    assert(select("#", utf8.codepoint(text, 3, 2)) == 0 and select("#", utf8.codepoint(text, 2, 4)) == 2)
    assert(utf8.codepoint("\xfd\xbf\xbf\xbf\xbf\xbf", 1, 1, true) == 0x7fffffff)
    check_error("invalid UTF-8 code", utf8.codepoint, text, 3)
    check_error("invalid UTF-8 code", utf8.codepoint, "\xed\xa0\x80")
    check_error("out of bounds", utf8.codepoint, "abc", 0)
    check_error("out of bounds", utf8.codepoint, "abc", 1, 4)
    check_error("out of bounds", utf8.codepoint, "", 1)
    local long = ("è"):rep(300)
    assert(select("#", utf8.codepoint(long, 1, -1)) == 300)
end

-- offset
do
    local positions = { 1, 2, 4, 7, 11 }
    for i, position in ipairs(positions) do
        assert(utf8.offset(text, i) == position)
        assert(i == 5 or utf8.offset(text, i - 5) == position)
    end
    assert(utf8.offset(text, 6) == nil and utf8.offset(text, -5) == nil)
    for i = 4, 6 do
        assert(utf8.offset(text, 0, i) == 4)
    end
    assert(utf8.offset(text, 0) == 1 and utf8.offset(text, 0, 11) == 11)
    assert(utf8.offset(text, 2, 4) == 7 and utf8.offset(text, -1, 4) == 2 and utf8.offset("", 1) == 1)
    check_error("initial position is a continuation byte", utf8.offset, text, 1, 3)
    check_error("position out of bounds", utf8.offset, text, 1, 12)
    check_error("position out of bounds", utf8.offset, text, 1, -11)
end

-- codes
do
    local i = 0
    local positions = { 1, 2, 4, 7 }
    for position, code in utf8.codes(text) do
        i = i + 1
        assert(position == positions[i] and code == codes[i])
    end
    assert(i == 4)
    for _ in utf8.codes("") do error("empty") end

    local function all(...)
        local count = 0
        for _ in utf8.codes(...) do count = count + 1 end
        return count
    end
    check_error("invalid UTF-8 code", all, "ab\xff")
    check_error("invalid UTF-8 code", all, "\x80")
    check_error("invalid UTF-8 code", all, "a\x80")
    check_error("invalid UTF-8 code", all, "\xc3\xa8\x80")
    check_error("invalid UTF-8 code", all, "\xed\xa0\x80")
    assert(all("\xed\xa0\x80a", true) == 2)
end

-- charpattern
do
    local i = 0
    for c in text:gmatch(utf8.charpattern) do
        i = i + 1
        assert(c == utf8.char(codes[i]))
    end
    assert(i == 4 and #utf8.charpattern == 14)
end
