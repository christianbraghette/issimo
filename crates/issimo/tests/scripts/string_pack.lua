
local pack, packsize, unpack = string.pack, string.packsize, string.unpack

local function check_error(message, f, ...)
    local ok, err = pcall(f, ...)
    assert(not ok and tostring(err):find(message, 1, true), tostring(err))
end

-- Sizes are those of a 32-bit system
do
    local sizes = { b = 1, B = 1, h = 2, H = 2, i = 4, I = 4, l = 4, L = 4, j = 4, J = 4, T = 4, f = 4, n = 4, d = 8,
        x = 1, c0 = 0, c12 = 12, i3 = 3, I16 = 16, [""] = 0, ["<>=! "] = 0 }
    for format, size in pairs(sizes) do
        assert(packsize(format) == size, format)
    end
end

-- Integers
do
    assert(pack("<i4", 0x01020304) == "\4\3\2\1")
    assert(pack(">i4", 0x01020304) == "\1\2\3\4")
    assert(pack("<I2 >I2", 0x0102, 0x0102) == "\2\1\1\2")
    assert(pack("=I2", 1) == pack("I2", 1))
    assert(pack("<i3", -2) == "\xfe\xff\xff")
    assert(pack("<i6", -2) == "\xfe\xff\xff\xff\xff\xff")
    assert(pack(">i6", -2) == "\xff\xff\xff\xff\xff\xfe")
    assert(pack("<I6", -2) == "\xfe\xff\xff\xff\0\0")
    assert(pack("B", "65") == "A" and pack("B", 65.0) == "A")

    for size = 1, 16 do
        for _, order in ipairs({ "<", ">" }) do
            local signed, unsigned = order .. "i" .. size, order .. "I" .. size
            local max = size < 4 and (1 << (size * 8 - 1)) - 1 or math.maxinteger
            for _, n in ipairs({ 0, 1, -1, 100, -100, max, -max - 1 }) do
                local s = pack(signed, n)
                assert(#s == size)
                local value, next = unpack(signed, s)
                assert(value == n and math.type(value) == "integer" and next == size + 1)
                if n >= 0 then
                    assert(unpack(unsigned, pack(unsigned, n)) == n)
                end
            end
            if size < 4 then
                check_error("integer overflow", pack, signed, max + 1)
                check_error("integer overflow", pack, signed, -max - 2)
                check_error("unsigned overflow", pack, unsigned, 1 << (size * 8))
                check_error("unsigned overflow", pack, unsigned, -1)
                local all = (1 << (size * 8)) - 1
                assert(unpack(unsigned, pack(unsigned, all)) == all)
            end
        end
    end
    assert(unpack("<I4", "\xff\xff\xff\xff") == -1)

    check_error("5-byte integer does not fit into Lua Integer", unpack, "<I5", "\0\0\0\0\1")
    check_error("8-byte integer does not fit into Lua Integer", unpack, ">i8", "\1\0\0\0\0\0\0\0")
    -- The sign is wrong.
    check_error("does not fit", unpack, "<i8", "\0\0\0\x80\0\0\0\0")
    check_error("does not fit", unpack, "<i8", "\0\0\0\0\xff\xff\xff\xff")
end

-- Floats
do
    assert(pack(">f", 1.5) == "\x3f\xc0\0\0" and pack("<n", 1.5) == "\0\0\xc0\x3f")
    assert(pack(">d", 1.5) == "\x3f\xf8\0\0\0\0\0\0" and pack(">d", 1) == "\x3f\xf0\0\0\0\0\0\0")
    for _, n in ipairs({ 0.0, -1.5, 0.1, 1e30, math.huge, -math.huge }) do
        for _, format in ipairs({ "<f", ">f", "<n", "<d", ">d" }) do
            local value = unpack(format, pack(format, n))
            assert(value == n and math.type(value) == "float")
        end
    end
    local nan = unpack("d", pack("d", 0 / 0))
    assert(nan ~= nan)
end

-- Strings
do
    assert(pack("z", "abc") == "abc\0" and pack("<s2", "abc") == "\3\0abc" and pack(">s", "a") == "\0\0\0\1a")
    assert(pack("c5", "abc") == "abc\0\0" and pack("c0", "") == "")
    assert(pack("z", 12) == "12\0")
    local long = ("x"):rep(255)
    local a, b, c, d, next = unpack("<s1 z c3 s4", pack("<s1 z c3 s4", long, "", "a\0b", long))
    assert(a == long and b == "" and c == "a\0b" and d == long and next == 256 + 1 + 3 + 259 + 1)

    check_error("string longer than given size", pack, "c2", "abc")
    check_error("string length does not fit in given size", pack, "s1", long .. "x")
    check_error("string contains zeros", pack, "z", "a\0b")
    check_error("unfinished string for format 'z'", unpack, "z", "abc")
    check_error("data string too short", unpack, "s1", "\4abc")
    check_error("data string too short", unpack, "s4", "\xff\xff\xff\xff")
    check_error("data string too short", unpack, "c4", "abc")
    check_error("data string too short", unpack, "c2147483639", "abc")
end

-- Padding and alignment
do
    assert(pack("<b x b", 1, 2) == "\1\0\2")
    assert(pack("<!4 b i4", 1, 2) == "\1\0\0\0\2\0\0\0")
    assert(pack("<!2 b i4", 1, 2) == "\1\0\2\0\0\0")
    assert(pack("<b i4", 1, 2) == "\1\2\0\0\0")
    assert(pack("<! b d", 1, 0) == "\1" .. ("\0"):rep(15))
    assert(pack("<!4 b Xi4 b", 1, 2) == "\1\0\0\0\2")
    assert(packsize("!8 b Xd") == 8 and packsize("!4 i4 Xi4") == 4)
    assert(pack("<!4 c1 c3 b", "a", "b", 1) == "ab\0\0\1")
    local a, b, next = unpack("<!4 b i4", "\1\0\0\0\2\0\0\0")
    assert(a == 1 and b == 2 and next == 9)
    -- The alignment is relative to the start of the string.
    assert(select("#", unpack("<!4 i4", "\0\0\0\0\5\0\0\0", 2)) == 2)
    assert(unpack("<!4 i4", "\0\0\0\0\5\0\0\0", 2) == 5)

    check_error("format asks for alignment not power of 2", pack, "!4 i3", 0)
    check_error("invalid next option for option 'X'", packsize, "X")
    check_error("invalid next option for option 'X'", packsize, "Xc1")
    check_error("invalid next option for option 'X'", packsize, "X i4")
    check_error("data string too short", unpack, "!4 b i4", "\1\0")
end

-- The position
do
    local data = pack("<I2 I2 I2", 1, 2, 3)
    assert(unpack("<I2", data, 3) == 2 and unpack("<I2", data, -2) == 3 and unpack("<I2", data, 0) == 1)
    assert(unpack("<I2", data, -100) == 1)
    assert(unpack("", data, 7) == 7 and unpack("", "") == 1)
    check_error("initial position out of string", unpack, "", data, 8)

    local position, sum = 1, 0
    while position <= #data do
        local n
        n, position = unpack("<I2", data, position)
        sum = sum + n
    end
    assert(sum == 6)
    local method, next = ("<I2"):unpack(data)
    assert(method == 1 and next == 3 and ("<I2"):pack(1) == "\1\0")
end

-- Other errors
do
    check_error("invalid format option 'y'", pack, "y")
    check_error("invalid format option 'r'", packsize, "i4r")
    check_error("missing size for format option 'c'", pack, "c", "a")
    check_error("integral size (17) out of limits [1,16]", packsize, "i17")
    check_error("integral size (0) out of limits [1,16]", pack, "i0", 1)
    check_error("out of limits", packsize, "!17")
    check_error("variable-length format", packsize, "s")
    check_error("variable-length format", packsize, "z")
    assert(packsize("c2147483639 c8") == math.maxinteger)
    check_error("format result too large", packsize, "c2147483639 c8 b")
    check_error("resulting string too large", pack, "c2147483639 c8 b", "", "", 1)
    check_error("#2 to 'pack' (number expected, got no value)", function() string.pack("i4") end)
    check_error("#3 to 'pack' (number expected, got string)", function() string.pack("i4i4", 1, "x") end)
    check_error("#2 to 'pack'", function() string.pack("i4", 1.5) end)
    check_error("#1 to 'packsize' (string expected, got no value)", function() string.packsize() end)
    local ok, err = pcall(function() string.pack("y") end)
    assert(err:find("^.-:[%d?]+: invalid format option"), err)
end

-- Many results
do
    local data = ("\7"):rep(500)
    local values = { unpack(("B"):rep(500), data) }
    assert(#values == 501 and values[1] == 7 and values[500] == 7 and values[501] == 501)
    assert(pack(("B"):rep(500), table.unpack(values, 1, 500)) == data)
end
