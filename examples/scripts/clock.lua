-- An app that waits for its next turn three times.
for second = 1, 3 do
    print("clock", second)
    coroutine.yield()
end
