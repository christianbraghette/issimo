-- Patterns and `string.format`.

local function check(expected, ...)
    local got = table.pack(...)
    for i = 1, got.n do got[i] = tostring(got[i]) end
    got = table.concat(got, "|")
    if got ~= expected then
        error("expected '" .. expected .. "', got '" .. got .. "'", 2)
    end
end

local function check_error(expected, f, ...)
    local ok, err = pcall(f, ...)
    if ok then error("expected '" .. expected .. "', got no error", 2) end
    if not err:find(expected, 1, true) then
        error("expected '" .. expected .. "', got '" .. err .. "'", 2)
    end
end

-- find
check("1|0", ("alo"):find(""))
check("4|3", ("alo"):find("", 10 - 6))
check("nil", ("alo"):find("", 10))
check("2|3", ("alo"):find("lo"))
check("nil", ("alo"):find("lo", 3))
check("4|6", ("a.b+c+d"):find("+c+", 1, true))
check("2|2|b", ("abc"):find("(b)"))
check("1|3|1|4", ("abc"):find("()abc()"))
check("3|3", ("a%b"):reverse():find("a"))
check("nil", (""):find("a"))
check("5|5", ("aaab\0"):find("%z") or 5, 5)
check("4|4", ("abc\0"):find("\0"))
check("3|5", ("xxabc"):find("abc", -3))

-- match
check("hello", ("hello world"):match("%w+"))
check("key|value", ("key = value"):match("^(%w+)%s*=%s*(%w+)$"))
check("nil", (" key"):match("^key"))
check("aaa", ("aaab"):match("a*"))
check("", ("baaab"):match("a*"))
check("aab", ("aaab"):match("a?a?b"))
check("<a>", ("<a><b>"):match("<.->"))
check("<a><b>", ("<a><b>"):match("<.*>"))
check("(a(b)c)", ("x(a(b)c)d)"):match("%b()"))
check("THE", ("THE (quick) fox"):match("%f[%a]%a+%f[%A]"))
check('"|it\'s', ([[say "it's" now]]):match([[(["'])(.-)%1]]))
check("]", ("a]b"):match("[]]"))
check("b", ("a]b"):match("[^]a]"))
check("-", ("a-b"):match("[a%-]", 2))
check("x-", ("x-y"):match("[a-z][-]"))
check("2024|12|18", ("2024-12-18"):match("(%d+)-(%d+)-(%d+)"))
check("a$", ("a$"):match("a$$"))
check("ab|b", ("ab"):match("(a(b))"))
check("0xFf", ("0xFf"):match("0x%x+"))
check("nil", ("abc"):match("%u"))
check("aaaa", ("aaaa"):match("^(a-)$"))

-- gmatch
local t = {}
for w in ("one two  three"):gmatch("%a+") do t[#t + 1] = w end
check("one,two,three", table.concat(t, ","))
t = {}
for k, v in ("a=1, b=2"):gmatch("(%w+)=(%w+)") do t[#t + 1] = k .. v end
check("a1,b2", table.concat(t, ","))
t = {}
for p in ("abc"):gmatch("()") do t[#t + 1] = p end
check("1,2,3,4", table.concat(t, ","))
t = {}
for a in ("xaab"):gmatch("a*") do t[#t + 1] = "<" .. a .. ">" end
check("<><aa><>", table.concat(t))
for _ in ("^a"):gmatch("^a") do t = "found" end
check("found", t)

-- gsub
check("hexxo worxd|3", ("hello world"):gsub("l", "x"))
check("hexlo world|1", ("hello world"):gsub("l", "x", 1))
check("hello hello world world|2", ("hello world"):gsub("%w+", "%0 %0"))
check("world hello|1", ("hello world"):gsub("(%w+) (%w+)", "%2 %1"))
check("-a-b-c-|4", ("abc"):gsub("", "-"))
check("-b-c-|3", ("abc"):gsub("a*", "-"))
check("xbc|1", ("abc"):gsub("^a", "x"))
check("aaa|0", ("aaa"):gsub("^b", "x"))
check("100%|1", ("100x"):gsub("x", "%%"))
check("HELLO|1", ("hello"):gsub("%w+", string.upper))
check("1 $b|2", ("$a $b"):gsub("%$(%w+)", { a = 1 }))
check("abc|3", ("abc"):gsub("%w", function() end))
check("a1b2|2", ("a_b_"):gsub("_", (function() local n = 0 return function() n = n + 1 return n end end)()))
check("lazy|1", ("x"):gsub("x", setmetatable({}, { __index = function() return "lazy" end })))
-- Callbacks can call and yield
local co = coroutine.wrap(function() return (("ab"):gsub("%w", function(c) return coroutine.yield(c) end)) end)
check("a", co())
check("b", co("1"))
check("12", co("2"))

-- A pattern that needs a very long time without backtracking limits still works for small inputs
check("nil", (("a"):rep(18)):match(("a?"):rep(18) .. ("a"):rep(18) .. "b"))
-- No native recursion
check("100000", #(("a"):rep(100000):match("^(" .. ("a"):rep(1000) .. ".-)$")))
check("50000", #(("("):rep(25000) .. (")"):rep(25000)):match("%b()"))

-- Errors
check_error("malformed pattern (ends with '%')", string.find, "a", "%")
check_error("malformed pattern (missing ']')", string.find, "a", "[a")
check_error("unfinished capture", string.find, "a", "(a")
check_error("invalid pattern capture", string.match, "a", "a)")
check_error("invalid capture index", string.find, "a", "%1")
check_error("missing '[' after '%f' in pattern", string.find, "a", "%fa")
check_error("missing arguments to '%b'", string.find, "a", "%b")
check_error("invalid use of '%' in replacement string", string.gsub, "a", "a", "%x")
check_error("invalid capture index %2 in replacement string", string.gsub, "a", "a", "%2")
check_error("invalid replacement value (a table)", string.gsub, "a", "a", function() return {} end)
check_error("too many captures", string.find, "a", ("()"):rep(40))
check_error("string/function/table expected", string.gsub, "a", "a")

-- format
local f = string.format
check("%", f("%%"))
check("5|-5|+5|  5|5  |005|-05", f("%d", 5), f("%d", -5), f("%+d", 5), f("%3d", 5), f("%-3d", 5), f("%03d", 5), f("%03d", -5))
check("005|  005|3", f("%.3d", 5), f("%5.3d", 5), f("%d", 3.0))
check("ff|FF|0xff|17|ffffffff", f("%x", 255), f("%X", 255), f("%#x", 255), f("%o", 15), f("%x", -1))
check("3.141593|3.14|3|  3.1|-3.1 ", f("%f", math.pi), f("%.2f", math.pi), f("%.0f", math.pi), f("%5.1f", math.pi), f("%-5.1f", -math.pi))
check("1.500000e+00|1.5e+10|1E-05", f("%e", 1.5), f("%.1e", 1.5e10), f("%.0E", 1e-5))
check("0.1|100000|1e+06|1.5|1e-05|0.0001", f("%g", 0.1), f("%g", 1e5), f("%g", 1e6), f("%g", 1.5), f("%g", 1e-5), f("%g", 1e-4))
check("1.00000|3.1", f("%#g", 1), f("%.2g", math.pi))
check("0x1p+0|0x1.8p+1|-0x1p-1|0x0p+0|0x1.8p+0", f("%a", 1), f("%a", 3), f("%a", -0.5), f("%a", 0), f("%.1a", 1.5))
check("inf|-inf|  inf", f("%f", 1 / 0), f("%g", -1 / 0), f("%5.1f", 1 / 0))
check("A|abc|ab|  abc|abc  ", f("%c", 65), f("%s", "abc"), f("%.2s", "abc"), f("%5s", "abc"), f("%-5s", "abc"))
check("nil true 1.0 12", f("%s %s %s %s", nil, true, 1.0, 12))
check("<obj> <obj>", f("%s %s", setmetatable({}, { __tostring = function() return "<obj>" end }), setmetatable({}, { __tostring = function() return "<obj>" end })))
check([["a\"b\\c\
\0\0011\9"]], f("%q", "a\"b\\c\n\0\0011\t"))
check("10|0x80000000|true|nil|1e9999", f("%q", 10), f("%q", math.mininteger), f("%q", true), f("%q", nil), f("%q", 1 / 0))
for _, v in ipairs({ "x\r\n\0\200z", 0.1, -7, 1e30, -0.0, math.mininteger }) do
    local copy = load("return " .. f("%q", v))()
    assert(copy == v and math.type(copy) == math.type(v))
end
check("(null)", f("%p", 5))
assert(f("%p", f) == f("%p", f) and f("%p", {}) ~= f("%p", print or f))
check_error("bad argument #2 to", function() return f("%d") end)
check_error("bad argument #2 to", function() return f("%d", "x") end)
check_error("number has no integer representation", f, "%d", 1.5)
check_error("invalid conversion '%y' to 'format'", f, "%y", 1)
check_error("invalid conversion '%' to 'format'", f, "%", 1)
check_error("'__tostring' must return a string", f, "%s", setmetatable({}, { __tostring = function() return {} end }))

-- rep
check("ababab|a,a||x", ("ab"):rep(3), ("a"):rep(2, ","), ("a"):rep(0), ("x"):rep(1, ","))
check("", (""):rep(math.maxinteger))
check_error("resulting string too large", string.rep, "ab", math.maxinteger)
