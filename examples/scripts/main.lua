-- Blinks the LED, with `set_led` from the firmware.
for i = 1, 3 do
    set_led(true)
    print("blink", i)
    set_led(false)
end
