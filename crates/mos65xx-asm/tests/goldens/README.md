# Opcode listings

The `*-opcodes.s` listings and the `*-opcodes.ref` images in this directory
are unmodified copies of the opcode test files of the cc65 project
(`test/asm/opcodes/` in <https://github.com/cc65/cc65>), with one exception
named below. They are covered by the license below. Everything else in this
repository is under the MIT license in the `LICENSE` file at the repository
root.

`65816-opcodes.s` and `65816-opcodes.ref` are this project's own, under the
MIT license: the cc65 project has no such pair. The listing has one line per
opcode and then the immediate operands once more for 16-bit registers. Its
image was not produced by this assembler. Each instruction was written out
from the opcode number and the byte order of its operand, and the mnemonic
and addressing mode of every opcode were compared with two independently
maintained opcode tables. ca65 (cc65 2.19, `ca65 65816-opcodes.s && ld65 -t
none`) assembles the listing as it is to the same image.

Each listing has one line per opcode, in opcode order, and selects its CPU
with a leading `.setcpu`. The `.ref` file is the image the listing assembles
to. The tests assemble each listing and compare the result with its image,
then disassemble the image and assemble it again.

## License of the files in this directory

This software is provided 'as-is', without any express or implied warranty.
In no event will the authors be held liable for any damages arising from
the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software in
   a product, an acknowledgment in the product documentation would be
   appreciated but is not required.

2. Altered source versions must be plainly marked as such, and must not
   be misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
