-- Runs from flash memory. `set_led` and `sleep_ms` are provided by the firmware.
print("hello from Lua on " .. board)

for i = 1, 5 do
    set_led(true)
    sleep_ms(100)
    set_led(false)
    sleep_ms(100)
end

print("blinked 5 times, " .. math.floor(collectgarbage("count") * 1024) .. " bytes in use")
