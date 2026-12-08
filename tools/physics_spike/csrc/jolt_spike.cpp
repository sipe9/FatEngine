// D-011 spike: the spike interface over Jolt Physics v5.7.0.
//
// This is the shape of the C layer a Jolt backend would need: Jolt is C++, so Rust reaches it
// through extern "C" functions like these. Threads come from Jolt's own JobSystemThreadPool in
// the spike; a backend would implement JPH::JobSystemWithBarrier over fe_core::jobs.
#include "spike.h"

#include <Jolt/Jolt.h>

#include <Jolt/Core/Factory.h>
#include <Jolt/Core/JobSystemThreadPool.h>
#include <Jolt/Core/TempAllocator.h>
#include <Jolt/Physics/Body/BodyCreationSettings.h>
#include <Jolt/Physics/Body/BodyLock.h>
#include <Jolt/Physics/Collision/CastResult.h>
#include <Jolt/Physics/Collision/NarrowPhaseQuery.h>
#include <Jolt/Physics/Collision/RayCast.h>
#include <Jolt/Physics/Collision/Shape/BoxShape.h>
#include <Jolt/Physics/PhysicsSettings.h>
#include <Jolt/Physics/PhysicsSystem.h>
#include <Jolt/Physics/StateRecorderImpl.h>
#include <Jolt/RegisterTypes.h>

#include <cstdarg>
#include <cstdio>
#include <mutex>
#include <string>
#include <vector>

using namespace JPH;

namespace
{
constexpr ObjectLayer kStatic = 0;
constexpr ObjectLayer kMoving = 1;
constexpr BroadPhaseLayer kBpStatic( 0 );
constexpr BroadPhaseLayer kBpMoving( 1 );

class BroadPhaseLayers final : public BroadPhaseLayerInterface
{
public:
	uint GetNumBroadPhaseLayers() const override
	{
		return 2;
	}
	BroadPhaseLayer GetBroadPhaseLayer( ObjectLayer layer ) const override
	{
		return layer == kStatic ? kBpStatic : kBpMoving;
	}
#if defined( JPH_EXTERNAL_PROFILE ) || defined( JPH_PROFILE_ENABLED )
	const char* GetBroadPhaseLayerName( BroadPhaseLayer layer ) const override
	{
		return layer == kBpStatic ? "static" : "moving";
	}
#endif
};

class ObjectVsBroadPhase final : public ObjectVsBroadPhaseLayerFilter
{
public:
	bool ShouldCollide( ObjectLayer layer, BroadPhaseLayer bp ) const override
	{
		return layer == kMoving || bp == kBpMoving;
	}
};

class ObjectPairs final : public ObjectLayerPairFilter
{
public:
	bool ShouldCollide( ObjectLayer a, ObjectLayer b ) const override
	{
		return a == kMoving || b == kMoving;
	}
};

std::once_flag gInit;

void TraceImpl( const char* fmt, ... )
{
	va_list args;
	va_start( args, fmt );
	vfprintf( stderr, fmt, args );
	va_end( args );
	fputc( '\n', stderr );
}

#ifdef JPH_ENABLE_ASSERTS
bool AssertFailedImpl( const char* expr, const char* message, const char* file, uint line )
{
	fprintf( stderr, "Jolt assert: %s:%u: (%s) %s\n", file, line, expr, message != nullptr ? message : "" );
	fflush( stderr );
	return true;
}
#endif

void InitJolt()
{
	std::call_once( gInit, [] {
		Trace = TraceImpl;
		JPH_IF_ENABLE_ASSERTS( AssertFailed = AssertFailedImpl; )
		RegisterDefaultAllocator();
		Factory::sInstance = new Factory();
		RegisterTypes();
	} );
}
} // namespace

struct FeSpikeWorld
{
	BroadPhaseLayers layers;
	ObjectVsBroadPhase objectVsBroadPhase;
	ObjectPairs objectPairs;
	PhysicsSystem physics;
	TempAllocatorImpl temp{ 128 * 1024 * 1024 };
	JobSystemThreadPool jobs;
	int collisionSteps = 1;
	std::vector<BodyID> bodies;
	std::vector<int> indexOf; // spike index by BodyID::GetIndex()
	std::string state;
};

extern "C" {

FeSpikeWorld* fe_jph_create( const FeSpikeConfig* config )
{
	InitJolt();
	FeSpikeWorld* w = new FeSpikeWorld();
	int workers = config->workers > 0 ? config->workers : 1;
	// The calling thread helps while it waits, so workers - 1 pool threads.
	w->jobs.Init( cMaxPhysicsJobs, cMaxPhysicsBarriers, workers - 1 );
	w->collisionSteps = config->subSteps > 0 ? config->subSteps : 1;
	uint maxBodies = (uint)( config->maxBodies > 0 ? config->maxBodies : 65536 );
	w->physics.Init( maxBodies, 0, 32768, 32768, w->layers, w->objectVsBroadPhase, w->objectPairs );
	w->physics.SetGravity( Vec3( 0.0f, -10.0f, 0.0f ) );
	return w;
}

void fe_jph_destroy( FeSpikeWorld* w )
{
	BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	for ( BodyID id : w->bodies )
	{
		bi.RemoveBody( id );
		bi.DestroyBody( id );
	}
	delete w;
}

int fe_jph_add_box( FeSpikeWorld* w, int dynamic, const double pos[3], const float rot[4], const float half[3],
					float friction, float density )
{
	BoxShape* shape = new BoxShape( Vec3( half[0], half[1], half[2] ) );
	shape->SetDensity( density );
	BodyCreationSettings settings( shape, RVec3( pos[0], pos[1], pos[2] ), Quat( rot[0], rot[1], rot[2], rot[3] ),
								   dynamic ? EMotionType::Dynamic : EMotionType::Static, dynamic ? kMoving : kStatic );
	settings.mFriction = friction;
	BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	BodyID id = bi.CreateAndAddBody( settings, dynamic ? EActivation::Activate : EActivation::DontActivate );
	if ( id.GetIndex() >= w->indexOf.size() )
	{
		w->indexOf.resize( 2 * id.GetIndex() + 64, -1 );
	}
	w->indexOf[id.GetIndex()] = (int)w->bodies.size();
	w->bodies.push_back( id );
	return (int)w->bodies.size() - 1;
}

void fe_jph_optimize( FeSpikeWorld* w )
{
	w->physics.OptimizeBroadPhase();
}

void fe_jph_step( FeSpikeWorld* w, float dt )
{
	w->physics.Update( dt, w->collisionSteps, &w->temp, &w->jobs );
}

void fe_jph_body( FeSpikeWorld* w, int index, FeSpikeBody* out )
{
	const BodyInterface& bi = w->physics.GetBodyInterfaceNoLock();
	BodyID id = w->bodies[(size_t)index];
	RVec3 p;
	Quat q;
	bi.GetPositionAndRotation( id, p, q );
	Vec3 v = bi.GetLinearVelocity( id );
	Vec3 a = bi.GetAngularVelocity( id );
	out->pos[0] = (double)p.GetX();
	out->pos[1] = (double)p.GetY();
	out->pos[2] = (double)p.GetZ();
	out->rot[0] = q.GetX();
	out->rot[1] = q.GetY();
	out->rot[2] = q.GetZ();
	out->rot[3] = q.GetW();
	out->lin[0] = v.GetX();
	out->lin[1] = v.GetY();
	out->lin[2] = v.GetZ();
	out->ang[0] = a.GetX();
	out->ang[1] = a.GetY();
	out->ang[2] = a.GetZ();
}

int fe_jph_awake_count( FeSpikeWorld* w )
{
	return (int)w->physics.GetNumActiveBodies( EBodyType::RigidBody );
}

void fe_jph_raycast( FeSpikeWorld* w, const double origin[3], const float translation[3], FeSpikeHit* out )
{
	*out = FeSpikeHit{};
	out->body = -1;
	RRayCast ray{ RVec3( origin[0], origin[1], origin[2] ), Vec3( translation[0], translation[1], translation[2] ) };
	RayCastResult result;
	if ( !w->physics.GetNarrowPhaseQuery().CastRay( ray, result ) )
	{
		return;
	}
	out->hit = 1;
	out->fraction = result.mFraction;
	uint32 index = result.mBodyID.GetIndex();
	out->body = index < w->indexOf.size() ? w->indexOf[index] : -1;
	RVec3 point = ray.GetPointOnRay( result.mFraction );
	out->point[0] = (double)point.GetX();
	out->point[1] = (double)point.GetY();
	out->point[2] = (double)point.GetZ();
	BodyLockRead lock( w->physics.GetBodyLockInterfaceNoLock(), result.mBodyID );
	if ( lock.Succeeded() )
	{
		Vec3 n = lock.GetBody().GetWorldSpaceSurfaceNormal( result.mSubShapeID2, point );
		out->normal[0] = n.GetX();
		out->normal[1] = n.GetY();
		out->normal[2] = n.GetZ();
	}
}

size_t fe_jph_save( FeSpikeWorld* w, const uint8_t** data )
{
	StateRecorderImpl recorder;
	w->physics.SaveState( recorder );
	w->state = recorder.GetData();
	*data = (const uint8_t*)w->state.data();
	return w->state.size();
}

int fe_jph_restore( FeSpikeWorld* w, const uint8_t* data, size_t size )
{
	StateRecorderImpl recorder;
	recorder.WriteBytes( data, size );
	return w->physics.RestoreState( recorder ) ? 1 : 0;
}

} // extern "C"
