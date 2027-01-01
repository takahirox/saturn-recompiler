package io.github.takahirox.recompiler;

import android.app.Activity;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.*;
import android.graphics.drawable.GradientDrawable;
import android.media.*;
import android.net.Uri;
import android.os.*;
import android.util.Log;
import android.view.*;
import android.widget.*;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.atomic.AtomicInteger;

public final class Player extends Activity {
    static final int MINT=0xff76edd1, INK=0xff0b1421, MUTED=0xffadbed0;
    final Handler ui=new Handler(Looper.getMainLooper());
    Uri disc,bios;
    boolean parallelAudio;
    FrameLayout root;
    TextView note;
    Controls controls;
    SurfaceView screen;
    static final class SurfaceState implements SurfaceHolder.Callback {
        int generation,width,height;
        public synchronized void surfaceCreated(SurfaceHolder holder){generation++;}
        public synchronized void surfaceChanged(SurfaceHolder holder,int format,int w,int h){width=w;height=h;}
        public synchronized void surfaceDestroyed(SurfaceHolder holder){width=height=0;}
        synchronized int show(Surface surface,ByteBuffer data,int dirty,long due){
            if(width==0||height==0||!surface.isValid())return 0;
            return Core.present(surface,generation,width,height,data,dirty,due==0?-1:System.nanoTime()-due);
        }
    }
    SurfaceState target;
    Button pause;
    volatile boolean paused,stop;
    Thread cpu;
    int dp(int value){return Math.round(getResources().getDisplayMetrics().density*value);}

    @Override public void onCreate(Bundle state){
        super.onCreate(state);
        root=new FrameLayout(this);
        root.setBackgroundColor(INK);
        root.setOnApplyWindowInsetsListener((v,i)->{
            v.setPadding(i.getSystemWindowInsetLeft(),i.getSystemWindowInsetTop(),
                         i.getSystemWindowInsetRight(),i.getSystemWindowInsetBottom());
            return i;
        });
        setContentView(root);
        menu(null);
    }
    TextView label(String text,int size,int color){
        TextView v=new TextView(this);
        v.setText(text); v.setTextSize(size); v.setTextColor(color);
        v.setPadding(0,dp(5),0,dp(6));
        return v;
    }
    Button button(String text,boolean primary,View.OnClickListener click){
        Button b=new Button(this);
        b.setAllCaps(false);b.setText(text);b.setTextSize(14);
        b.setTextColor(primary?INK:Color.WHITE);b.setMinWidth(0);
        b.setPadding(dp(12),0,dp(12),0);
        GradientDrawable bg=new GradientDrawable();
        bg.setCornerRadius(dp(12));bg.setColor(primary?MINT:0xea243449);
        b.setBackground(bg);b.setOnClickListener(click);
        return b;
    }
    void row(LinearLayout parent,View child){
        LinearLayout.LayoutParams p=new LinearLayout.LayoutParams(-1,dp(50));
        p.topMargin=dp(10);parent.addView(child,p);
    }
    void menu(String error){
        getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        root.removeAllViews();
        controls=null;
        ScrollView scroll=new ScrollView(this);
        LinearLayout body=new LinearLayout(this);
        body.setOrientation(LinearLayout.VERTICAL);
        body.setPadding(dp(30),dp(44),dp(30),dp(34));
        body.addView(label("ARM64    /    LOCAL PLAYER",12,MINT));
        TextView title=label("Saturn AOT",35,Color.WHITE);
        title.setTypeface(Typeface.DEFAULT_BOLD);body.addView(title);
        body.addView(label("Open a local disc to compile and play. Your files and saves stay on this device.",16,MUTED));
        if(error!=null)body.addView(label(error,15,0xffffad91));
        row(body,button(bios==null?"Choose BIOS  ·  optional":"Clear BIOS  ·  512 KiB selected",false,v->{
            if(bios==null)pick(1);else{bios=null;menu(null);}
        }));
        row(body,button("Open disc",true,v->pick(2)));
        if(disc!=null)row(body,button("Play last selection",false,v->start()));
        CheckBox audio=new CheckBox(this);
        audio.setText("Parallel audio (experimental)");
        audio.setChecked(parallelAudio);
        audio.setOnCheckedChangeListener((box,on)->parallelAudio=on);
        row(body,audio);
        body.addView(label("Leave off if sound stutters or gameplay slows down.",13,MUTED));
        body.addView(label("CHD, ISO or a single raw data track. Use your own 512 KiB BIOS for retail discs.",14,MUTED));
        body.addView(label("Turn the phone sideways for a larger view. Use touch controls or a connected keyboard.",14,MUTED));
        scroll.addView(body);
        root.addView(scroll,new FrameLayout.LayoutParams(Math.min(dp(510),getResources().getDisplayMetrics().widthPixels),-1,Gravity.CENTER));
    }
    void pick(int code){
        Intent i=new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*");
        i.putExtra(Intent.EXTRA_LOCAL_ONLY,true);
        startActivityForResult(i,code);
    }
    @Override protected void onActivityResult(int request,int result,Intent intent){
        super.onActivityResult(request,result,intent);
        if(result!=RESULT_OK||intent==null||intent.getData()==null)return;
        if(request==1){
            try(ParcelFileDescriptor selected=local(intent.getData())){
                long size=selected.getStatSize();
                if(size>=0&&size!=524288)throw new IOException();
                bios=intent.getData();menu(null);
            }catch(Exception invalid){menu("Choose an uncompressed 512 KiB BIOS.");}
        }
        if(request==2){disc=intent.getData();start();}
    }
    void start(){
        if(cpu!=null)return;
        root.removeAllViews();
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        paused=stop=false;
        Core.cancel(false);
        // Vulkan scales the guest texture into the 4:3 surface. Android
        // keeps controls on a separate layer.
        screen=new SurfaceView(this){
            @Override protected void onMeasure(int wSpec,int hSpec){
                int w=MeasureSpec.getSize(wSpec),h=MeasureSpec.getSize(hSpec);
                int available=Math.max(1,h);
                int width=Math.min(w,available*4/3);
                setMeasuredDimension(width,width*3/4);
            }
        };
        // Both Vulkan and the bitmap fallback accept an RGBA surface.
        screen.getHolder().setFormat(PixelFormat.RGBA_8888);

        target=new SurfaceState();
        screen.getHolder().addCallback(target);
        root.addView(screen,screenLayout());
        controls=new Controls(this);root.addView(controls);
        LinearLayout bar=new LinearLayout(this);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setPadding(dp(8),dp(4),dp(8),0);
        bar.addView(button("Close",false,v->finishGame()),new LinearLayout.LayoutParams(-2,dp(40)));
        note=label("Opening disc",13,MINT);note.setGravity(Gravity.CENTER);
        note.setBackgroundColor(0xbb0b1421);
        bar.addView(note,new LinearLayout.LayoutParams(0,-2,1));
        pause=button("Pause",false,v->pause(!paused));
        bar.addView(pause,new LinearLayout.LayoutParams(-2,dp(40)));
        root.addView(bar,new FrameLayout.LayoutParams(-1,-2));
        cpu=new Thread(null,this::play,"Saturn CPU",8*1024*1024);
        cpu.start();ui.post(progress);
    }
    FrameLayout.LayoutParams screenLayout(){
        boolean portrait=getResources().getConfiguration().orientation==Configuration.ORIENTATION_PORTRAIT;
        FrameLayout.LayoutParams p=new FrameLayout.LayoutParams(-1,-1,
            portrait?Gravity.TOP|Gravity.CENTER_HORIZONTAL:Gravity.CENTER);
        p.topMargin=portrait?dp(60):0;
        return p;
    }
    final Runnable progress=new Runnable(){
        public void run(){
            if(cpu==null||stop)return;
            int stage=Core.stage();
            if(stage>=30)return;
            note.setText(stage>=20?"Inspecting boot · "+(stage-19):stage>=10?"Compiling ARM64 · "+(stage-9):"Analyzing disc");
            ui.postDelayed(this,200);
        }
    };
    void pause(boolean value){
        paused=value;controls.reset();
        pause.setText(value?"Resume":"Pause");
    }
    void finishGame(){
        stop=true;Core.cancel(true);
        note.setText("Closing");
    }
    @Override public void onBackPressed(){if(cpu!=null)finishGame();else super.onBackPressed();}
    @Override protected void onPause(){if(cpu!=null)pause(true);super.onPause();}
    @Override protected void onDestroy(){if(cpu!=null)finishGame();super.onDestroy();}
    @Override public boolean dispatchKeyEvent(KeyEvent e){
        if(controls!=null&&controls.key(e))return true;
        return super.dispatchKeyEvent(e);
    }
    @Override public void onConfigurationChanged(Configuration c){
        super.onConfigurationChanged(c);
        if(cpu==null)menu(null);else screen.setLayoutParams(screenLayout());
    }
    // A full queue drops an unsubmitted picture. The CPU never waits for
    // the GPU or writes into a snapshot currently being rasterized.
    static final class Frame {
        final int slot;
        final ByteBuffer data=Core.buffer(Core.VIDEO);
        int dirty;
        long due;
        Frame(int slot){this.slot=slot;}
    }
    final class Display implements Runnable {
        final ArrayBlockingQueue<Frame> free=new ArrayBlockingQueue<>(3), frames=new ArrayBlockingQueue<>(3);
        final AtomicInteger drawn=new AtomicInteger();
        volatile boolean ended;
        volatile String failure;
        Display(){for(int i=0;i<3;i++)free.add(new Frame(i));}
        void submit(long due){
            Frame v=free.poll();
            if(v!=null){v.due=due;v.dirty=Core.snapshot(v.data,v.slot);frames.add(v);}
        }
        // A resize or surface replacement can invalidate a locked buffer
        // before the compositor accepts it. Only retry failed submissions.
        volatile String renderer="Starting";
        int rejected;
        boolean post(SurfaceHolder holder,Canvas canvas){
            try{
                holder.unlockCanvasAndPost(canvas);
                rejected=0;
                return true;
            }catch(IllegalArgumentException|IllegalStateException stale){
                if(++rejected>3)throw stale;
                return false;
            }
        }
        public void run(){
            boolean vulkan=true;
            int pending=-1;
            ByteBuffer pixels=null;
            Bitmap bitmap=null;
            SurfaceView view=screen;
            SurfaceHolder holder=view.getHolder();
            Paint paint=new Paint(Paint.FILTER_BITMAP_FLAG);
            try{
                while(!ended){
                    Frame frame=frames.take();
                    ByteBuffer data=frame.data;
                    pending|=frame.dirty;
                    Surface surface=holder.getSurface();
                    if(!surface.isValid()){free.add(frame);continue;}
                    if(vulkan){
                        int shown=target.show(surface,data,pending,frame.due);
                        if(shown>=0){
                            if(shown>0){
                                renderer=shown==2?"Vulkan":"Vulkan · CPU";
                                pending=0;
                                drawn.incrementAndGet();
                            }
                            free.add(frame);
                            continue;
                        }
                        vulkan=false;
                        Log.w("SaturnVideo","Vulkan unavailable, using software composition");
                        pixels=Core.buffer(Core.PIXELS);
                    }
                    renderer="CPU";
                    int size=Core.draw(data,pixels);
                    free.add(frame);
                    int w=size>>>16,h=size&65535;
                    if(w==0||h==0||!holder.getSurface().isValid())continue;
                    if(bitmap==null||bitmap.getWidth()!=w||bitmap.getHeight()!=h){
                        bitmap=Bitmap.createBitmap(w,h,Bitmap.Config.ARGB_8888);
                        ui.post(()->{if(!ended)holder.setFixedSize(w,h);});
                    }
                    pixels.rewind();bitmap.copyPixelsFromBuffer(pixels);
                    Canvas canvas;
                    try{canvas=holder.lockCanvas();}catch(IllegalStateException unavailable){continue;}
                    if(canvas==null)continue;
                    boolean posted;
                    try{
                        int width=canvas.getWidth(),height=canvas.getHeight();
                        if(width==w&&height==h)canvas.drawBitmap(bitmap,0,0,null);
                        else canvas.drawBitmap(bitmap,null,new Rect(0,0,width,height),paint);
                    }finally{posted=post(holder,canvas);}
                    if(!posted)continue;
                    drawn.incrementAndGet();
                }
            }catch(InterruptedException finished){Thread.currentThread().interrupt();}
            catch(RuntimeException e){failure="Display failed · "+e.getClass().getSimpleName();}
            finally{Core.detach();}
        }
    }
    ParcelFileDescriptor local(Uri uri)throws IOException{
        ParcelFileDescriptor fd=getContentResolver().openFileDescriptor(uri,"r");
        if(fd==null)throw new IOException("Cannot open selection");
        return fd;
    }
    void play(){
        String error=null;
        AudioTrack track=null;
        Display display=null;Thread video=null;
        try{
            try(ParcelFileDescriptor d=local(disc);ParcelFileDescriptor b=bios==null?null:local(bios)){
                String reason=Core.open(d.getFd(),b==null?-1:b.getFd(),getNoBackupFilesDir().getAbsolutePath(),false);
                if(reason!=null)throw new IOException(reason);
                if(parallelAudio&&!Core.parallelAudio())throw new IOException("Cannot start audio worker");
            }
            int min=AudioTrack.getMinBufferSize(44100,AudioFormat.CHANNEL_OUT_STEREO,AudioFormat.ENCODING_PCM_16BIT);
            track=new AudioTrack.Builder().setAudioAttributes(new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_GAME).setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(44100).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                .setBufferSizeInBytes(Math.max(min,4*Core.PCM)).build();
            ByteBuffer pcm=Core.buffer(Core.PCM);
            display=new Display();video=new Thread(display,"Saturn video");video.start();
            int f=0,peak=0,pad=0;
            boolean debug=(getApplicationInfo().flags&2)!=0;
            long last=System.nanoTime(),deadline=0;
            // Prime the queue before starting the device clock.
            boolean playing=false;
            while(!stop){
                if(display.failure!=null)throw new IOException(display.failure);
                if(paused){
                    if(playing)track.pause();
                    if(!Core.flush())throw new IOException("Backup save failed");
                    while(paused&&!stop)Thread.sleep(30);
                    if(!stop&&playing)track.play();
                    last=System.nanoTime();
                    deadline=0;
                    continue;
                }
                // AudioTrack can unblock several writes at once. After
                // priming, pace input and snapshots at 735 samples per field
                // so those bursts do not exhaust the video buffer pool.
                if(playing&&f>=4){
                    long now=System.nanoTime();
                    long due=deadline==0?now:deadline+16_666_667L;
                    long wait=due-now;
                    // Keep phase across brief delays. Drop stale deadlines
                    // after a stall longer than three fields.
                    deadline=wait < -50_000_000L?now:due;
                    if(wait>0)Thread.sleep(wait/1_000_000L,(int)(wait%1_000_000L));
                    if(paused||stop)continue;
                }
                int input=controls.sample();pad|=input;
                int code=Core.field(f++,input,pcm);
                if(code!=0)throw new IOException(String.format("Stopped %d · PC %08x / %08x",code,Core.stat(1),Core.stat(2)));
                display.submit(deadline);
                pcm.rewind();
                if(debug)for(int i=0;i<Core.PCM;i+=2)peak=Math.max(peak,Math.abs((int)pcm.getShort(i)));
                while(pcm.hasRemaining()&&!stop){
                    if(track.write(pcm,pcm.remaining(),AudioTrack.WRITE_BLOCKING)<=0)throw new IOException("Audio output failed");
                }
                if(!playing&&f>=2&&!stop){track.play();playing=true;}
                if(f%120==0&&!Core.flush())throw new IOException("Backup save failed");
                long now=System.nanoTime();
                if(now-last>=1000000000){
                    int fps=Math.round(display.drawn.getAndSet(0)*1e9f/(now-last));
                    String info=fps+" FPS · "+display.renderer+(Core.stage()==31?" · Cached":"");
                    ui.post(()->note.setText(info));
                    if(debug)Log.i("SaturnTest",info+" fields="+f+" peak="+peak+" pad="+pad+" played="+track.getPlaybackHeadPosition()+" underruns="+track.getUnderrunCount()+" soundFault="+Core.stat(193));
                    last=now;pad=peak=0;
                }
            }
        }catch(Exception e){error=e.getMessage()==null?e.getClass().getSimpleName():e.getMessage();}
        finally{
            if(video!=null){
                display.ended=true;video.interrupt();
                try{video.join();}catch(InterruptedException e){Thread.currentThread().interrupt();}
            }
            if(track!=null)track.release();
            if(!Core.flush())error="Backup save failed";
            Core.close();
            final String message=stop&&"Stopped".equals(error)?null:error;
            ui.post(()->{cpu=null;ui.removeCallbacks(progress);if(!isDestroyed())menu(message);});
        }
    }
}
