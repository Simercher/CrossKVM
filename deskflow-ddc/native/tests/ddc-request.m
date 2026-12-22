// Checks the DDC/CI packets m1ddc builds. Never opens a display or sends DDC.
@import Foundation;
#include <assert.h>
#include <stdio.h>
#include "i2c.h"

// Requests are checksummed from the display's write address (0x6E) and the
// source address, which is sent as the I2C offset instead of in the packet.
static UInt8 checksum(const DDCPacket *packet, int length) {
    UInt8 value = 0x6E ^ packet->inputAddr;
    for (int i = 0; i < length; ++i) value ^= packet->data[i];
    return value;
}

int main(void) {
    DDCPacket input = createDDCPacket(INPUT);
    prepareDDCRead(&input);
    assert(input.data[0] == 0x82 && input.data[1] == 0x01 && input.data[2] == INPUT);
    assert(input.data[3] == 0xDC);
    assert(input.data[3] == checksum(&input, 3));

    // LG's alternate input control uses a different source address.
    DDCPacket alternate = createDDCPacket(INPUT_ALT);
    prepareDDCRead(&alternate);
    assert(alternate.inputAddr == ALTERNATE_INPUT_ADDRESS);
    assert(alternate.data[3] == checksum(&alternate, 3));

    DDCPacket write = createDDCPacket(INPUT);
    prepareDDCWrite(&write, 0x0F);
    assert(write.data[5] == checksum(&write, 5));

    puts("DDC request: read, alternate-address and write checksums passed; no native calls");
}
