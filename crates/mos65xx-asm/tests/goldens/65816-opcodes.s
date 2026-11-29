        .setcpu "65816"

        brk
        ora ($12,x)
        cop $12
        ora $12,s
        tsb $12
        ora $12
        asl $12
        ora [$12]
        php
        ora #$12
        asl a
        phd
        tsb $3456
        ora $3456
        asl $3456
        ora $789abc
        bpl *+$12
        ora ($12),y
        ora ($12)
        ora ($12,s),y
        trb $12
        ora $12,x
        asl $12,x
        ora [$12],y
        clc
        ora $3456,y
        inc a
        tcs
        trb $3456
        ora $3456,x
        asl $3456,x
        ora $789abc,x
        jsr $3456
        and ($12,x)
        jsl $789abc
        and $12,s
        bit $12
        and $12
        rol $12
        and [$12]
        plp
        and #$12
        rol a
        pld
        bit $3456
        and $3456
        rol $3456
        and $789abc
        bmi *+$12
        and ($12),y
        and ($12)
        and ($12,s),y
        bit $12,x
        and $12,x
        rol $12,x
        and [$12],y
        sec
        and $3456,y
        dec a
        tsc
        bit $3456,x
        and $3456,x
        rol $3456,x
        and $789abc,x
        rti
        eor ($12,x)
        wdm $12
        eor $12,s
        mvp #$12,#$34
        eor $12
        lsr $12
        eor [$12]
        pha
        eor #$12
        lsr a
        phk
        jmp $3456
        eor $3456
        lsr $3456
        eor $789abc
        bvc *+$12
        eor ($12),y
        eor ($12)
        eor ($12,s),y
        mvn #$12,#$34
        eor $12,x
        lsr $12,x
        eor [$12],y
        cli
        eor $3456,y
        phy
        tcd
        jml $789abc
        eor $3456,x
        lsr $3456,x
        eor $789abc,x
        rts
        adc ($12,x)
        per *+$1234
        adc $12,s
        stz $12
        adc $12
        ror $12
        adc [$12]
        pla
        adc #$12
        ror a
        rtl
        jmp ($3456)
        adc $3456
        ror $3456
        adc $789abc
        bvs *+$12
        adc ($12),y
        adc ($12)
        adc ($12,s),y
        stz $12,x
        adc $12,x
        ror $12,x
        adc [$12],y
        sei
        adc $3456,y
        ply
        tdc
        jmp ($3456,x)
        adc $3456,x
        ror $3456,x
        adc $789abc,x
        bra *+$12
        sta ($12,x)
        brl *+$1234
        sta $12,s
        sty $12
        sta $12
        stx $12
        sta [$12]
        dey
        bit #$12
        txa
        phb
        sty $3456
        sta $3456
        stx $3456
        sta $789abc
        bcc *+$12
        sta ($12),y
        sta ($12)
        sta ($12,s),y
        sty $12,x
        sta $12,x
        stx $12,y
        sta [$12],y
        tya
        sta $3456,y
        txs
        txy
        stz $3456
        sta $3456,x
        stz $3456,x
        sta $789abc,x
        ldy #$12
        lda ($12,x)
        ldx #$12
        lda $12,s
        ldy $12
        lda $12
        ldx $12
        lda [$12]
        tay
        lda #$12
        tax
        plb
        ldy $3456
        lda $3456
        ldx $3456
        lda $789abc
        bcs *+$12
        lda ($12),y
        lda ($12)
        lda ($12,s),y
        ldy $12,x
        lda $12,x
        ldx $12,y
        lda [$12],y
        clv
        lda $3456,y
        tsx
        tyx
        ldy $3456,x
        lda $3456,x
        ldx $3456,y
        lda $789abc,x
        cpy #$12
        cmp ($12,x)
        rep #$12
        cmp $12,s
        cpy $12
        cmp $12
        dec $12
        cmp [$12]
        iny
        cmp #$12
        dex
        wai
        cpy $3456
        cmp $3456
        dec $3456
        cmp $789abc
        bne *+$12
        cmp ($12),y
        cmp ($12)
        cmp ($12,s),y
        pei ($12)
        cmp $12,x
        dec $12,x
        cmp [$12],y
        cld
        cmp $3456,y
        phx
        stp
        jml [$3456]
        cmp $3456,x
        dec $3456,x
        cmp $789abc,x
        cpx #$12
        sbc ($12,x)
        sep #$12
        sbc $12,s
        cpx $12
        sbc $12
        inc $12
        sbc [$12]
        inx
        sbc #$12
        nop
        xba
        cpx $3456
        sbc $3456
        inc $3456
        sbc $789abc
        beq *+$12
        sbc ($12),y
        sbc ($12)
        sbc ($12,s),y
        pea $3456
        sbc $12,x
        inc $12,x
        sbc [$12],y
        sed
        sbc $3456,y
        plx
        xce
        jsr ($3456,x)
        sbc $3456,x
        inc $3456,x
        sbc $789abc,x

        .a16
        .i16

        ora #$1234
        and #$1234
        eor #$1234
        adc #$1234
        bit #$1234
        ldy #$1234
        ldx #$1234
        lda #$1234
        cpy #$1234
        cmp #$1234
        cpx #$1234
        sbc #$1234
