
-- A quicksort that works in place, with the same algorithm as ltablib.c of PUC-Rio Lua: the pivot is the
-- median of three elements, and only the smaller partition is sorted recursively, so that the depth is
-- at most log2(n).

local function less(a, b, cmp)
    if cmp == nil then
        return a < b
    end
    return cmp(a, b)
end

-- sorts arr[lo ..= up] (inclusive, one-indexed)
--
-- `level` is the position of the caller of table.sort, for `error`.
local function sort(arr, lo, up, cmp, level)
    -- Only changed after a bad partition. This is not `math.random`, as sorting must not change its state.
    local random = 0

    while lo < up do
        -- Sort the first, middle, and last element. The outer ones then stop the loops below.
        local first, last = arr[lo], arr[up]
        if less(last, first, cmp) then
            arr[lo], arr[up] = last, first
        end
        local size = up - lo
        if size == 1 then
            return
        end

        local mid = lo + size // 2
        if random ~= 0 and size > 100 then
            -- Any element in the two middle quarters
            local quarter = size // 4
            mid = lo + quarter + random % (quarter * 2)
        end
        local pivot = arr[mid]
        first = arr[lo]
        if less(pivot, first, cmp) then
            arr[mid], arr[lo] = first, pivot
            pivot = first
        else
            last = arr[up]
            if less(last, pivot, cmp) then
                arr[mid], arr[up] = last, pivot
                pivot = last
            end
        end
        if size == 2 then
            return
        end

        -- Keep the pivot at up - 1 while creating the partitions.
        arr[mid], arr[up - 1] = arr[up - 1], pivot
        local i, j = lo, up - 1
        while true do
            local left, right
            i = i + 1
            left = arr[i]
            j = j - 1
            if cmp == nil then
                while left < pivot do
                    if i == up - 1 then
                        error("invalid order function for sorting", level)
                    end
                    i = i + 1
                    left = arr[i]
                end
                right = arr[j]
                while pivot < right do
                    if j < i then
                        error("invalid order function for sorting", level)
                    end
                    j = j - 1
                    right = arr[j]
                end
            else
                while cmp(left, pivot) do
                    if i == up - 1 then
                        error("invalid order function for sorting", level)
                    end
                    i = i + 1
                    left = arr[i]
                end
                right = arr[j]
                while cmp(pivot, right) do
                    if j < i then
                        error("invalid order function for sorting", level)
                    end
                    j = j - 1
                    right = arr[j]
                end
            end
            if j < i then
                break
            end
            arr[i], arr[j] = right, left
        end
        arr[up - 1], arr[i] = arr[i], arr[up - 1]

        -- Now arr[lo ..= i - 1] <= arr[i] <= arr[i + 1 ..= up]
        local smaller
        if i - lo < up - i then
            sort(arr, lo, i - 1, cmp, level + 1)
            smaller = i - lo
            lo = i + 1
        else
            sort(arr, i + 1, up, cmp, level + 1)
            smaller = up - i
            up = i - 1
        end
        if (up - lo) // 128 > smaller then
            random = random * 1103515245 + 12345
        end
    end
end

local arr, cmp = ...
if not is_table(arr) then
    error("bad argument #1 to 'sort' (table expected, got " .. type(arr) .. ")", 2)
end
local len = #arr
if len > 1 then
    if len >= 0x7fffffff then
        error("bad argument #1 to 'sort' (array too big)", 2)
    end
    if cmp ~= nil and type(cmp) ~= "function" then
        error("bad argument #2 to 'sort' (function expected, got " .. type(cmp) .. ")", 2)
    end
    sort(arr, 1, len, cmp, 3)
end
