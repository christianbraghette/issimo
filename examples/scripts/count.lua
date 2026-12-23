-- Counts for a long time, so that the firmware can pause it.
local count = 0
for i = 1, 200000 do
    count = count + 1
    if i % 1000 == 0 then
        tick()
    end
end
print("counted to", count)
