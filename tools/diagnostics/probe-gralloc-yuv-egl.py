import ctypes, os, sys
u32=ctypes.c_uint; i32=ctypes.c_int; f32=ctypes.c_float; P=ctypes.POINTER
def out(*a):
    print(*a); sys.stdout.flush()
# Surfaceless context: no display server is needed for a pbuffer.
os.environ['HYBRIS_EGLPLATFORM']='null'
for name in ('/usr/lib/libhybris/eglplatform_null.so','/usr/lib/libhybris-eglplatformcommon.so.1'):
    try:
        ctypes.CDLL(name, mode=ctypes.RTLD_GLOBAL); out('preloaded', name)
    except OSError as e: out('not loaded', name, e)
gr=ctypes.CDLL('/usr/lib/libgralloc.so.1', mode=ctypes.RTLD_GLOBAL)
egl=ctypes.CDLL('libEGL.so.1', mode=ctypes.RTLD_GLOBAL)
gl=ctypes.CDLL('libGLESv2.so.2')
gr.hybris_gralloc_initialize.argtypes=[i32]; gr.hybris_gralloc_initialize.restype=i32
gr.hybris_gralloc_allocate.argtypes=[u32,u32,i32,u32,P(ctypes.c_void_p),P(u32)]; gr.hybris_gralloc_allocate.restype=i32
gr.hybris_gralloc_lock.argtypes=[ctypes.c_void_p,i32,i32,i32,i32,i32,P(ctypes.c_void_p)]; gr.hybris_gralloc_lock.restype=i32
gr.hybris_gralloc_unlock.argtypes=[ctypes.c_void_p]; gr.hybris_gralloc_unlock.restype=i32
gr.hybris_gralloc_release.argtypes=[ctypes.c_void_p,i32]; gr.hybris_gralloc_release.restype=i32
vp=ctypes.c_void_p
egl.eglGetDisplay.argtypes=[vp]; egl.eglGetDisplay.restype=vp
egl.eglInitialize.argtypes=[vp,P(i32),P(i32)]; egl.eglInitialize.restype=u32
egl.eglChooseConfig.argtypes=[vp,P(i32),P(vp),i32,P(i32)]; egl.eglChooseConfig.restype=u32
egl.eglBindAPI.argtypes=[u32]; egl.eglBindAPI.restype=u32
egl.eglCreatePbufferSurface.argtypes=[vp,vp,P(i32)]; egl.eglCreatePbufferSurface.restype=vp
egl.eglCreateContext.argtypes=[vp,vp,vp,P(i32)]; egl.eglCreateContext.restype=vp
egl.eglMakeCurrent.argtypes=[vp,vp,vp,vp]; egl.eglMakeCurrent.restype=u32
egl.eglGetProcAddress.argtypes=[ctypes.c_char_p]; egl.eglGetProcAddress.restype=vp
egl.eglGetError.restype=i32
egl.eglQueryString.argtypes=[vp,i32]; egl.eglQueryString.restype=ctypes.c_char_p
def proc(name):
    p=egl.eglGetProcAddress(name)
    if not p: raise SystemExit('missing '+name)
    return ctypes.CFUNCTYPE(vp)(p)
create_image=ctypes.CFUNCTYPE(vp,vp,vp,u32,vp,P(i32))(egl.eglGetProcAddress(b'eglCreateImageKHR'))
destroy_image=ctypes.CFUNCTYPE(u32,vp,vp)(egl.eglGetProcAddress(b'eglDestroyImageKHR'))
image_target=ctypes.CFUNCTYPE(None,u32,vp)(egl.eglGetProcAddress(b'glEGLImageTargetTexture2DOES'))
def glfn(name,rest,*args):
    f=getattr(gl,name); f.restype=rest; f.argtypes=list(args); return f
gen_tex=glfn('glGenTextures',None,i32,P(u32)); bind_tex=glfn('glBindTexture',None,u32,u32)
tex_param=glfn('glTexParameteri',None,u32,u32,i32); get_error=glfn('glGetError',u32)
get_string=glfn('glGetString',ctypes.c_char_p,u32)
create_shader=glfn('glCreateShader',u32,u32); compile_shader=glfn('glCompileShader',None,u32)
shader_source=glfn('glShaderSource',None,u32,i32,P(ctypes.c_char_p),P(i32))
get_shaderiv=glfn('glGetShaderiv',None,u32,u32,P(i32)); shader_log=glfn('glGetShaderInfoLog',None,u32,i32,P(i32),ctypes.c_char_p)
create_program=glfn('glCreateProgram',u32); attach=glfn('glAttachShader',None,u32,u32); link=glfn('glLinkProgram',None,u32)
get_programiv=glfn('glGetProgramiv',None,u32,u32,P(i32)); program_log=glfn('glGetProgramInfoLog',None,u32,i32,P(i32),ctypes.c_char_p)
use_program=glfn('glUseProgram',None,u32); get_uniform=glfn('glGetUniformLocation',i32,u32,ctypes.c_char_p)
uniform1i=glfn('glUniform1i',None,i32,i32); get_attrib=glfn('glGetAttribLocation',i32,u32,ctypes.c_char_p)
enable_attrib=glfn('glEnableVertexAttribArray',None,u32); attrib_ptr=glfn('glVertexAttribPointer',None,u32,i32,u32,ctypes.c_ubyte,ctypes.c_void_p)
viewport=glfn('glViewport',None,i32,i32,i32,i32); clear=glfn('glClear',None,u32); clear_color=glfn('glClearColor',None,f32,f32,f32,f32)
draw_arrays=glfn('glDrawArrays',None,u32,i32,i32); finish=glfn('glFinish',None)
read_pixels=glfn('glReadPixels',None,i32,i32,i32,i32,u32,u32,ctypes.c_void_p)

class NativeBase(ctypes.Structure):
    _fields_=[('magic',i32),('version',i32),('reserved',ctypes.c_void_p*4),('inc_ref',ctypes.c_void_p),('dec_ref',ctypes.c_void_p)]
class NWB(ctypes.Structure):
    _fields_=[('common',NativeBase),('width',i32),('height',i32),('stride',i32),('format',i32),('usage_deprecated',i32),
              ('layer_count',ctypes.c_size_t),('reserved_ptr',ctypes.c_void_p),('handle',ctypes.c_void_p),('usage',ctypes.c_uint64),
              ('reserved_proc',ctypes.c_void_p*7)]
out('sizeof ANativeWindowBuffer =', ctypes.sizeof(NWB))

dpy=egl.eglGetDisplay(None); out('display', hex(dpy or 0))
major=i32(); minor=i32()
assert egl.eglInitialize(dpy,ctypes.byref(major),ctypes.byref(minor))==1, hex(egl.eglGetError())
out('EGL', major.value, minor.value, egl.eglQueryString(dpy,0x3055))  # EGL_VERSION
attribs=(i32*13)(0x3033,1,0x3040,4,0x3024,8,0x3023,8,0x3022,8,0x3021,8,0x3038)
cfg=vp(); n=i32()
assert egl.eglChooseConfig(dpy,attribs,ctypes.byref(cfg),1,ctypes.byref(n))==1 and n.value==1, hex(egl.eglGetError())
assert egl.eglBindAPI(0x30A0)==1  # EGL_OPENGL_ES_API
surf=egl.eglCreatePbufferSurface(dpy,cfg,(i32*3)(0x3057,64,0x3038)); assert surf, hex(egl.eglGetError())
ctx=egl.eglCreateContext(dpy,cfg,None,(i32*3)(0x3098,2,0x3038)); assert ctx, hex(egl.eglGetError())
assert egl.eglMakeCurrent(dpy,surf,surf,ctx)==1, hex(egl.eglGetError())
out('GL vendor', get_string(0x1F00), 'renderer', get_string(0x1F01), 'version', get_string(0x1F02))
exts=get_string(0x1F03).decode()
out('has OES_EGL_image_external:', 'GL_OES_EGL_image_external' in exts)

def shader(kind,src):
    s=create_shader(kind); buf=ctypes.c_char_p(src.encode()); shader_source(s,1,ctypes.byref(buf),None); compile_shader(s)
    ok=i32(); get_shaderiv(s,0x8B81,ctypes.byref(ok)); log=ctypes.create_string_buffer(2048); shader_log(s,2048,None,log)
    if not ok.value: raise SystemExit('shader error: '+log.value.decode())
    return s
vert=shader(0x8B31,"attribute vec2 pos; attribute vec2 uv; varying vec2 v; void main(){ v=uv; gl_Position=vec4(pos,0.0,1.0); }")
frag=shader(0x8B30,"#extension GL_OES_EGL_image_external : require\nprecision mediump float; uniform samplerExternalOES tex; varying vec2 v; void main(){ gl_FragColor = texture2D(tex, v); }")
prog=create_program(); attach(prog,vert); attach(prog,frag); link(prog)
ok=i32(); get_programiv(prog,0x8B82,ctypes.byref(ok)); log=ctypes.create_string_buffer(2048); program_log(prog,2048,None,log)
if not ok.value: raise SystemExit('program error: '+log.value.decode())
use_program(prog); uniform1i(get_uniform(prog,b'tex'),0)


def err(): return get_error()
# The driver calls inc_ref/dec_ref on the client-buffer struct; both must be callable.
NOOP=ctypes.CFUNCTYPE(None,ctypes.c_void_p)(lambda p: None)
gen_fbo=glfn('glGenFramebuffers',None,i32,P(u32)); bind_fbo=glfn('glBindFramebuffer',None,u32,u32)
fbo_tex_image=glfn('glTexImage2D',None,u32,i32,i32,i32,i32,i32,u32,u32,ctypes.c_void_p)
attach_fbo=glfn('glFramebufferTexture2D',None,u32,u32,u32,u32,i32); fbo_status=glfn('glCheckFramebufferStatus',u32,u32)
tex_param(0x0DE1,0x2801,0x2600)
fbo=u32(); fbotex=u32(); gen_fbo(1,ctypes.byref(fbo)); gen_tex(1,ctypes.byref(fbotex)); bind_tex(0x0DE1,fbotex)
fbo_tex_image(0x0DE1,0,0x8058,64,64,0,0x1908,0x1401,None)
for k in (0x2801,0x2800): tex_param(0x0DE1,k,0x2600)
bind_fbo(0x8D40,fbo); attach_fbo(0x8D40,0x8CE0,0x0DE1,fbotex,0)
out('offscreen FBO status', hex(fbo_status(0x8D40)))
def draw_and_sample():
    bind_fbo(0x8D40,fbo); viewport(0,0,64,64); get_error(); clear_color(0,0,1,1); clear(0x4000); draw_arrays(5,0,4); finish()
    px=[]
    for (x,y) in ((16,48),(48,48),(16,16),(48,16)):
        buf=(ctypes.c_ubyte*4)(); read_pixels(x,y,1,1,0x1908,0x1401,buf); px.append(tuple(buf)[:3])
    e=err()
    if e: out('   GL error after draw: %#x'%e)
    return px, e
def close(a,b,t=8): return all(abs(x-y)<=t for x,y in zip(a,b))

def attempt(fmt, name, usage, external=True):
    handle=vp(); stride=u32()
    rc=gr.hybris_gralloc_allocate(W,H,fmt,usage,ctypes.byref(handle),ctypes.byref(stride))
    if rc!=0 or not handle.value:
        out('%-14s usage=%#x allocate rc=%d'%(name,usage,rc)); return
    stride=stride.value
    addr=vp(); rc=gr.hybris_gralloc_lock(handle,0x33,0,0,W,H,ctypes.byref(addr))
    if rc!=0 or not addr.value:
        out('%-14s usage=%#x stride=%d lock rc=%d'%(name,usage,stride,rc)); gr.hybris_gralloc_release(handle,1); return
    if fmt==5:
        b=bytearray(stride*H*4)
        for r in range(H):
            row=r*stride*4
            for x0,col in ((0,(255,255,255,255)),(W//2,(255,0,0,255))):
                for k in range(W//2): b[row+(x0+k)*4:row+(x0+k)*4+4]=bytes(col)
        ctypes.memmove(addr.value,bytes(b),len(b))
    else:
        paint(addr.value, quadrants, stride)
    gr.hybris_gralloc_unlock(handle)
    out('%-14s usage=%#x stride=%d first Y bytes=%s V=%s U=%s'%(name,usage,stride,
        bytes((ctypes.c_ubyte*4).from_address(addr.value)).hex(),
        bytes((ctypes.c_ubyte*2).from_address(addr.value+stride*H)).hex(),
        bytes((ctypes.c_ubyte*2).from_address(addr.value+stride*H+(stride//2)*(H//2))).hex()))
    nwb=NWB(); nwb.common.magic=0x5f626672; nwb.common.version=ctypes.sizeof(NWB)
    nwb.common.inc_ref=ctypes.cast(NOOP,ctypes.c_void_p); nwb.common.dec_ref=ctypes.cast(NOOP,ctypes.c_void_p)
    nwb.width=W; nwb.height=H; nwb.stride=stride; nwb.format=fmt; nwb.usage_deprecated=usage
    nwb.layer_count=1; nwb.handle=handle; nwb.usage=usage
    egl.eglGetError()
    image=create_image(dpy,None,0x3140,ctypes.byref(nwb),None); e1=egl.eglGetError()
    if not image:
        out('   eglCreateImageKHR failed eglError=%#x'%e1); gr.hybris_gralloc_release(handle,1); return
    tex=u32(); gen_tex(1,ctypes.byref(tex)); target=0x8D65 if external else 0x0DE1
    bind_tex(0x0DE1,0)
    get_error(); bind_tex(target,tex)
    for k in (0x2802,0x2803): tex_param(target,k,0x812F)
    for k in (0x2801,0x2800): tex_param(target,k,0x2600)
    image_target(target,image); e2=err()
    use_program(prog_ext if external else prog_2d)
    px,e3=draw_and_sample()
    bind_tex(target,0)
    destroy_image(dpy,None) if False else destroy_image(dpy,image)
    glfn('glDeleteTextures',None,i32,P(u32))(1,ctypes.byref(tex))
    gr.hybris_gralloc_release(handle,1)
    gl_order=all(close(a,b) for a,b in zip(px,expected)); flip=all(close(a,b) for a,b in zip((px[2],px[3],px[0],px[1]),expected))
    out('   %s pixels=%s glErrors after bind=%#x after draw=%#x  %s'%('external' if external else 'sampler2D',px,e2,e3,
        'MATCH(GL orientation)' if gl_order else ('MATCH(Android flip)' if flip else ('black' if all(p==(0,0,0) for p in px) else 'unexpected'))))

quadrants=((235,128,128),(81,90,240),(41,240,110),(145,54,34))
expected=((255,255,255),(255,0,0),(0,0,255),(0,255,0))
W,H=1920,810
def paint(addr, quadrants, stride):
    luma=stride*H; cs=stride//2; ch=H//2
    ydata=bytearray(stride*H); udata=bytearray(cs*ch); vdata=bytearray(cs*ch)
    for r in range(H):
        q=0 if r<H//2 else 2
        ydata[r*stride:r*stride+W]=bytes([quadrants[q][0]])*(W//2)+bytes([quadrants[q+1][0]])*(W//2)
    for r in range(ch):
        q=0 if r<ch//2 else 2; left=quadrants[q]; right=quadrants[q+1]
        udata[r*cs:r*cs+cs]=bytes([left[1]])*(cs//2)+bytes([right[1]])*(cs//2)
        vdata[r*cs:r*cs+cs]=bytes([left[2]])*(cs//2)+bytes([right[2]])*(cs//2)
    ctypes.memmove(addr,bytes(ydata),len(ydata))
    ctypes.memmove(addr+luma,bytes(vdata),len(vdata))
    ctypes.memmove(addr+luma+cs*ch,bytes(udata),len(udata))
def host_handle_copy(handle):
    """A second native_handle with duplicated descriptors: what Binder unflattening produces."""
    header=(i32*3).from_address(handle); nfd,nint=header[1],header[2]
    words=list((i32*(3+nfd+nint)).from_address(handle))
    copy=(i32*(3+nfd+nint))()
    copy[0]=12; copy[1]=nfd; copy[2]=nint
    for i in range(nfd): copy[3+i]=os.dup(words[3+i])
    for i in range(nint): copy[3+nfd+i]=words[3+nfd+i]
    return copy
def nwb_for(handle,fmt,usage,stride):
    n=NWB(); n.common.magic=0x5f626672; n.common.version=ctypes.sizeof(NWB)
    n.common.inc_ref=ctypes.cast(NOOP,ctypes.c_void_p); n.common.dec_ref=ctypes.cast(NOOP,ctypes.c_void_p)
    n.width=W; n.height=H; n.stride=stride; n.format=fmt; n.usage_deprecated=usage; n.layer_count=1
    n.handle=handle; n.usage=usage
    return n
def image_for(nwb):
    egl.eglGetError(); image=create_image(dpy,None,0x3140,ctypes.byref(nwb),None)
    return image, egl.eglGetError()
def bind_external(image):
    bind_tex(0x0DE1,0)   # a 2D binding on the same unit makes the external sampler incomplete
    tex=u32(); gen_tex(1,ctypes.byref(tex)); get_error(); bind_tex(0x8D65,tex)
    for k in (0x2802,0x2803): tex_param(0x8D65,k,0x812F)
    for k in (0x2801,0x2800): tex_param(0x8D65,k,0x2600)
    image_target(0x8D65,image); e=err()
    if e: out('   glEGLImageTargetTexture2DOES glError', hex(e))
    return tex
def unbind(tex):
    bind_tex(0x8D65,0); glfn('glDeleteTextures',None,i32,P(u32))(1,ctypes.byref(tex))
prog_ext=prog
a_pos=get_attrib(prog,b'pos'); a_uv=get_attrib(prog,b'uv'); enable_attrib(a_pos); enable_attrib(a_uv)
verts=(f32*16)(-1,-1,0,0, 1,-1,1,0, -1,1,0,1, 1,1,1,1)
attrib_ptr(a_pos,2,0x1406,0,16,ctypes.cast(ctypes.addressof(verts),ctypes.c_void_p))
attrib_ptr(a_uv,2,0x1406,0,16,ctypes.cast(ctypes.addressof(verts)+8,ctypes.c_void_p))
quadrants_alt=((16,128,128),(145,54,34),(81,90,240),(235,128,128))
use_program(prog_ext)
expected_alt=((0,0,0),(0,255,0),(255,0,0),(255,255,255))
handle=vp(); stride=u32()
rc=gr.hybris_gralloc_allocate(W,H,0x32315659,0x133,ctypes.byref(handle),ctypes.byref(stride)); assert rc==0, rc
stride=stride.value
def matches(px, exp):
    flip=(px[2],px[3],px[0],px[1])
    if all(close(a,b) for a,b in zip(flip,exp)): return True
    return False

addr=vp(); assert gr.hybris_gralloc_lock(handle,0x33,0,0,W,H,ctypes.byref(addr))==0
paint(addr.value,quadrants,stride); out('unlock orig ->', gr.hybris_gralloc_unlock(handle))
copy=host_handle_copy(handle.value); copy_ref=ctypes.cast(copy,ctypes.c_void_p)
out('copy built (no registerBuffer on it)')
# Match the copy with its allocation the way the shim will: kcmp(KCMP_FILE) on the dmabuf descriptor.
libc=ctypes.CDLL(None, use_errno=True)
def same_file(a,b):
    ctypes.set_errno(0); r=libc.syscall(378, os.getpid(), os.getpid(), 0, a, b); return (r==0, r, ctypes.get_errno())
orig_words=list((i32*64).from_address(handle.value))
a=orig_words[3+1]; b=copy[3+1]
d=os.dup(0)
out('kcmp self-test dup(stdin):', same_file(0,d), ' kcmp(same dmabuf) ->', same_file(a,b), ' kcmp(dmabuf vs stdin) ->', same_file(a,0))
os.close(d)
nwb=nwb_for(handle,0x32315659,0x133,stride)
image,e1=image_for(nwb); out('image from ORIGINAL handle ->', hex(image or 0), 'eglError', hex(e1)); assert image
tex=bind_external(image)
px,_=draw_and_sample(); out('copied handle: sampled', px, 'MATCH' if matches(px,expected) else 'MISMATCH')

# Live update through the ORIGINAL allocation's lock, after the image exists.
addr=vp(); assert gr.hybris_gralloc_lock(handle,0x33,0,0,W,H,ctypes.byref(addr))==0
paint(addr.value,quadrants_alt,stride); out('unlock orig ->', gr.hybris_gralloc_unlock(handle))
px,_=draw_and_sample(); out('after rewrite: sampled', px, 'MATCH' if matches(px,expected_alt) else 'MISMATCH')

# Lock through the COPIED (retained) handle, like a GraphicBuffer that crossed Binder.
addr2=vp(); rc=gr.hybris_gralloc_lock(copy_ref,0x33,0,0,W,H,ctypes.byref(addr2)); out('lock(copy) rc=%d addr=%#x'%(rc,addr2.value or 0))
if rc==0:
    paint(addr2.value,quadrants,stride); out('unlock(copy) ->', gr.hybris_gralloc_unlock(copy_ref))
    px,_=draw_and_sample(); out('after rewrite through copy: sampled', px, 'MATCH' if matches(px,expected) else 'MISMATCH')

# Streaming: alternating content, written through the copy, sampled every frame.
bad=0; N=30
for i in range(N):
    q=quadrants if i%2==0 else quadrants_alt; e=expected if i%2==0 else expected_alt
    addr2=vp()
    if gr.hybris_gralloc_lock(copy_ref,0x33,0,0,W,H,ctypes.byref(addr2))!=0: bad+=1000; break
    paint(addr2.value,q,stride); gr.hybris_gralloc_unlock(copy_ref)
    px,_=draw_and_sample()
    if not matches(px,e): bad+=1
out('streaming %d frames: mismatches=%d'%(N,bad))
unbind(tex); out('destroy image ->', destroy_image(dpy,image), 'glError', hex(err()))
header=(i32*3).from_address(copy_ref.value)
for i in range(header[1]): os.close((i32*64).from_address(copy_ref.value)[3+i])
out('copy descriptors closed')
out('release(orig,1) ->', gr.hybris_gralloc_release(handle,1))
out('done')
