@group(0) @binding(0) var<storage,read> info:array<u32>;
@group(0) @binding(1) var<storage,read> sprites:array<u32>;
@group(0) @binding(2) var<storage,read> vram:array<u32>;

@vertex fn vertex(@builtin(vertex_index) i:u32) -> @builtin(position) vec4f {
    let xy = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(xy * 2.0 - 1.0, 0.0, 1.0);
}

fn byteAt(a:u32) -> u32 {
    return (vram[(a & 524287u) >> 2u] >> ((a & 3u)*8u)) & 255u;
}
fn word(a:u32) -> u32 {
    let x = vram[(a & 524287u) >> 2u] >> ((a & 2u)*8u);
    return ((x & 255u) << 8u) | ((x >> 8u) & 255u);
}
fn rgb(c:u32) -> u32 {
    let x = ((c & 31u)<<3u) | ((c & 992u)<<6u) | ((c & 31744u)<<9u);
    return 0xff000000u | x | ((x>>5u) & 0x070707u);
}
fn hidden(ctrl:u32, x:u32, line:u32, sw:bool) -> bool {
    let both = (ctrl & 128u) != 0u;
    if ((ctrl & 42u) == 0u) { return both; }
    for (var j=0u; j<3u; j++) {
        let rule = ctrl >> (2u*j);
        if ((rule & 2u)==0u) {continue;}
        let bounds = info[line+j];
        let inside = select(x>=(bounds&65535u) && x<=(bounds>>16u), sw, j==2u);
        if ((inside != ((rule&1u)!=0u)) != both) {return !both;}
    }
    return both;
}
// Q26 split at bit 16. A line is at most 352 source dots, so the
// fractional multiply and carry are exact even for negative steps.
fn coordinate(i:u32, x:u32) -> u32 {
    let carry = (info[i+1u]+x*info[i+3u])>>16u;
    return (info[i]+x*info[i+2u]+carry)>>10u;
}
fn screen(n:u32, x:u32, y:u32) -> u32 {
    let rotated=info[n]==4u;
    let format=info[n+3u];
    let width=info[n+4u];
    var u=0u;
    var v=0u;
    if (rotated) {
        let dx=select(0u,1u,info[0]>=640u);
        let dy=select(0u,1u,info[1]>=448u);
        let col=x>>dx;
        let line=y>>dy;
        let mode=info[232];
        if (mode==0u) {return info[info[14]+line*(info[0]>>dx)+col];}
        let first=info[14]+line*9u;
        let header=info[first];
        let second=header>>10u;
        let split=(header>>1u)&511u;
        let row=select(first,second,second!=0u && col>=split);
        if ((info[row]&1u)==0u) {return 0u;}
        u=coordinate(row+1u,col);
        v=coordinate(row+5u,col);
        if (mode!=1u) {
            let w=select(2048u<<info[n+8u],width,width!=0u);
            let h=select(2048u<<info[n+9u],info[n+5u],width!=0u);
            if (u>=select(w,512u,mode==4u) || v>=select(h,512u,mode==4u)) {return 0u;}
        }
    } else {
        let rows=info[n+21u];
        let r=select(n+13u,rows+y*4u,rows!=0u);
        let vc=info[n+22u];
        let mosaic=info[n+23u];
        var sx=x;
        var sy=y;
        if (mosaic!=0u) {
            sx-=sx%((mosaic&15u)+1u);
            sy-=sy%((mosaic>>4u)+1u);
        }
        let fx=info[r];
        var fy=info[r+1u]+sy*info[r+3u];
        if (vc!=0u) {
            let cell=(sx+((fx>>8u)&7u))>>3u;
            let addr=(vc&0xffffffu)+cell*(vc>>24u);
            fy+=((word(addr)&2047u)<<8u)+(word(addr+2u)>>8u);
        }
        u=(fx+sx*info[r+2u])>>8u;
        v=fy>>8u;
    }
    var base=0u;
    var palette=0u;
    var dot=0u;
    if (width!=0u) {
        base=info[n+10u]<<17u;
        palette=info[n+11u];
        dot=(v&(info[n+5u]-1u))*width+(u&(width-1u));
    } else {
        let shift=info[n+6u];
        let pnc=info[n+7u];
        let pw=info[n+8u];
        let ph=info[n+9u];
        let cells=select(2u,4u,rotated);
        let plane=((u>>(9u+pw))&(cells-1u))+cells*((v>>(9u+ph))&(cells-1u));
        let page=((u>>9u)&pw)+(((v>>9u)&ph)<<pw);
        let map=(info[select(n+18u,233u,rotated)+plane/2u]>>(8u*(plane&1u)))&63u;
        let bits=9u-shift;
        let start=((info[n+10u]*64u+map)&(0xffffffffu<<(pw+ph)))+page;
        let cell=(((v&511u)>>shift)<<bits)+((u&511u)>>shift);
        let small=(pnc&32768u)!=0u;
        let addr=((start<<(2u*bits))+cell)<<select(2u,1u,small);
        let a=word(addr);
        var flip=0u;
        if (small) {
            let ext=(pnc&16384u)!=0u;
            let low=a&select(1023u,4095u,ext);
            var ch=low|((pnc&select(31u,28u,ext))<<10u);
            if (shift==4u) {ch=(low<<2u)|(pnc&3u)|((pnc&select(28u,16u,ext))<<10u);}
            base=ch*32u;
            palette=select((a>>12u)*256u,(a>>12u)*16u+((pnc&224u)<<3u),format==0u);
            flip=select((a>>10u)&3u,0u,ext);
        } else {
            base=(word(addr+2u)&32767u)*32u;
            palette=(a&127u)*16u;
            flip=a>>14u;
        }
        let mask=(1u<<shift)-1u;
        if ((flip&1u)!=0u) {u^=mask;}
        if ((flip&2u)!=0u) {v^=mask;}
        let part=((v&mask)>>3u)*2u+((u&mask)>>3u);
        dot=part*64u+(v&7u)*8u+(u&7u);
    }
    let solid=info[n+17u]!=0u;
    var key=0u;
    var index=0u;
    if (format==0u) {
        key=(byteAt(base+dot/2u)>>select(4u,0u,(dot&1u)!=0u))&15u;
        index=palette+key;
    } else if (format==1u) {
        key=byteAt(base+dot);
        index=(palette&1792u)+key;
    } else if (format==2u) {
        key=word(base+dot*2u)&2047u;
        index=key;
    } else if (format==3u) {
        let c=word(base+dot*2u);
        return select(0u,rgb(c),solid || (c&32768u)!=0u);
    } else {
        let a=word(base+dot*4u);
        let b=word(base+dot*4u+2u);
        return select(0u,0xff000000u|((a&255u)<<16u)|b,solid || (a&32768u)!=0u);
    }
    return select(0u,info[256u+((index+info[n+12u])&2047u)],solid || key!=0u);
}
struct Dot { color:u32, bit:u32, ratio:u32, blend:bool }
fn channels(c:u32)->vec3u {
    return (vec3u(c)>>vec3u(0,8,16))&vec3u(255);
}
@fragment fn fragment(@builtin(position) pos:vec4f)->@location(0) vec4f {
    let x=u32(pos.x);
    let y=u32(pos.y);
    let i=y*info[0]+x;
    // Complex line modes arrive as already composed software pixels.
    if (info[1]==0u) {return unpack4x8unorm(info[4u+i]);}
    let line=2304u+y*3u;
    let eight=info[227]!=0u;
    let shift=select(1u,2u,eight);
    let sx=info[228];
    let dot=(y>>info[229])*(info[0]>>sx)+(x>>sx);
    let lane=(dot&select(1u,3u,eight))*select(16u,8u,eight);
    let s=(sprites[dot>>shift]>>lane)&select(65535u,255u,eight);
    let spctl=info[142];
    let kind=spctl&15u;
    let sw=(spctl&48u)==16u && kind>=2u && kind<=7u && (s&32768u)!=0u;
    let direct=(spctl&15u)<8u && (s&32768u)!=0u && (spctl&32u)!=0u;
    let value=select(s,0u,direct);
    let id=(value>>info[137])&info[138];
    let ratio=(value>>info[139])&info[140];
    let key=((value&info[141])+info[143])&2047u;
    var priority=select(info[144u+id],0u,s==0u || sw || hidden(info[4],x,line,sw));
    let threshold=(spctl>>8u)&7u;
    var blend=false;
    switch ((spctl>>12u)&3u) {
        case 0u: {blend=priority<=threshold;}
        case 1u: {blend=priority==threshold;}
        case 2u: {blend=priority>=threshold;}
        default: {blend=direct || (info[160u+key/32u]&(1u<<(key&31u)))!=0u;}
    }
    let obj=Dot(select(info[256u+key],rgb(s),direct),64u,info[152u+ratio],
                blend && (info[3]&64u)!=0u);
    let back=Dot(info[line+2u],32u,info[136],false);
    var front=Dot(0u,0u,0u,false);
    var second=back;
    let ctrl=info[3];
    for(var j=0u;j<info[2];j++){
        let n=16u+j*24u;
        if (priority>=info[n+2u]) {
            priority=0u;
            if (front.color!=0u) {second=obj;break;}
            front=obj;
            if (!front.blend) {break;}
        }
        if (hidden(info[n+1u],x,line,sw)) {continue;}
        let color=screen(n,x,y);
        if (color==0u) {continue;}
        let bit=1u<<info[n];
        let d=Dot(color,bit,info[n+20u],(ctrl&bit)!=0u);
        if (front.color!=0u) {second=d;break;}
        front=d;
        if (!front.blend) {break;}
        if ((info[224]&bit)!=0u) {
            second=Dot(info[info[226]+y],0u,info[225],false);
            break;
        }
    }
    if (priority!=0u) {
        if (front.color==0u) {front=obj;}
        else if (second.bit==32u) {second=obj;}
    }
    if (front.color==0u) {front=back;}
    var c=channels(front.color);
    if (front.blend && !hidden(info[5],x,line,sw)) {
        let b=channels(second.color);
        let t=1u+select(front.ratio,second.ratio,(ctrl&512u)!=0u);
        c=select((c*(32u-t)+b*t)>>vec3u(5),min(c+b,vec3u(255)),(ctrl&256u)!=0u);
    }
    let colors=select(6u,info[230]+8u*(y>>info[231]),info[230]!=0u);
    if ((info[colors]&front.bit)!=0u) {
        let a=colors+select(2u,5u,(info[colors+1u]&front.bit)!=0u);
        let offset=bitcast<vec3i>(vec3u(info[a],info[a+1u],info[a+2u]));
        c=vec3u(clamp(vec3i(c)+offset,vec3i(0),vec3i(255)));
    }
    return vec4f(vec3f(c)/255.0,1.0);
}
